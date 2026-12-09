//! The HUD painted from a [`Snapshot`] as its [`Config`] asks: a panel (rows down, the frame rate
//! large at its top) or a bar (cells across), on a rounded, see-through ground with a thin accent
//! bar, the figures in the settings menu's faces (Bahnschrift for figures, Verdana for labels,
//! `super::super::painted::canvas`), coloured by the target rate, and the frame-time graph with
//! the target's frame time as a dashed line. Laid out at a 1080-line reference and scaled.

use super::super::painted::canvas::{Align, Canvas, FIGURES};
use super::config::{Config, Orientation, Palette, Widget, rate_colour};
use super::shapes::{Rect, Surface};
use super::snapshot::Snapshot;

/// A piece of a row's figure: a value in its colour, or a unit (smaller, in the label's colour).
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Bit {
    Value(String, [u8; 3]),
    Unit(String),
}

/// A thin bar under a row: parts (share of the track, colour) from the left, and a mark.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Meter {
    parts: Vec<(f32, [u8; 3])>,
}

/// A row of a panel or a cell of a bar.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Item {
    /// The frame rate, large, and the rate shown with frame generation.
    Head {
        fps: String,
        colour: [u8; 3],
        shown: Option<String>,
    },
    /// A label at the left and its figure at the right.
    Line {
        label: String,
        bits: Vec<Bit>,
        meter: Option<Meter>,
    },
    Graph,
    /// The card's memory by pool: a stacked bar and the largest pools.
    Pools {
        meter: Meter,
        rows: Vec<(String, String, [u8; 3])>,
    },
}

fn t(key: &'static str) -> &'static str {
    vx_core::i18n::lookup(key).unwrap_or(key)
}

/// A preset's name in the language shown.
fn preset_name(p: super::config::Preset) -> &'static str {
    use super::config::Preset;
    t(match p {
        Preset::Minimal => "hud.preset.minimal",
        Preset::Compact => "hud.preset.compact",
        Preset::Standard => "hud.preset.standard",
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

/// A size as GB with a decimal from 1 GB on, else MB.
fn size(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", gb(bytes))
    } else {
        format!("{} MB", bytes >> 20)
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
        .map_or("", |m| m.1);
    t(nearest)
}

/// The rows (or cells) `config`'s widgets make of `s`.
pub(super) fn items(s: &Snapshot, c: &Config, p: &Palette, bar: bool) -> Vec<Item> {
    let rate = |v: Option<f32>| v.map_or(p.label, |v| rate_colour(c, p, v));
    let line = |label: &str, bits: Vec<Bit>| Item::Line {
        label: label.to_owned(),
        bits,
        meter: None,
    };
    let value = |text: String| Bit::Value(text, p.value);
    let unit = |text: &str| Bit::Unit(text.to_owned());
    let missing = || vec![Bit::Value(DASH.to_owned(), p.label)];
    let r = &s.rates;
    let mut out = Vec::new();
    for &w in c.widgets_now() {
        match w {
            Widget::Fps => out.push(Item::Head {
                fps: whole(r.fps),
                colour: rate(r.fps),
                shown: s.shown_fps.map(|v| format!("{v:.0}")),
            }),
            Widget::FrameTime => out.push(line(
                t("hud.label.frametime"),
                match r.frame_ms {
                    Some(ms) => vec![
                        Bit::Value(tenth(ms), rate(Some(1000.0 / ms.max(0.001)))),
                        unit("ms"),
                    ],
                    None => missing(),
                },
            )),
            Widget::Low1 | Widget::Low01 => {
                let (key, v) = if w == Widget::Low1 {
                    ("hud.label.low1", r.low1)
                } else {
                    ("hud.label.low01", r.low01)
                };
                out.push(line(
                    t(key),
                    if v.is_some() {
                        vec![Bit::Value(whole(v), rate(v)), unit("fps")]
                    } else {
                        missing()
                    },
                ));
            }
            Widget::MinMaxAvg => out.push(line(
                t("hud.label.minmaxavg"),
                if r.avg.is_some() {
                    vec![
                        Bit::Value(whole(r.min), rate(r.min)),
                        unit("/"),
                        Bit::Value(whole(r.avg), rate(r.avg)),
                        unit("/"),
                        Bit::Value(whole(r.max), rate(r.max)),
                        unit("fps"),
                    ]
                } else {
                    missing()
                },
            )),
            Widget::Graph => out.push(Item::Graph),
            Widget::Gpu => {
                let mut bits = match s.gpu_busy {
                    Some(b) => vec![value(format!("{b:.0}")), unit("%")],
                    None => missing(),
                };
                if let Some(ms) = s.gpu_ms {
                    bits.extend([value(tenth(ms)), unit("ms")]);
                }
                out.push(line(t("hud.label.gpu"), bits));
            }
            Widget::Cpu => {
                let mut bits = match s.cpu_load {
                    Some(l) => vec![value(format!("{l:.0}")), unit("%")],
                    None => Vec::new(),
                };
                if let Some(ms) = s.cpu_ms {
                    bits.extend([value(tenth(ms)), unit("ms")]);
                }
                out.push(line(
                    t("hud.label.cpu"),
                    if bits.is_empty() { missing() } else { bits },
                ));
            }
            Widget::Vram => match s.vram {
                Some((used, budget)) => {
                    let over = used > budget;
                    let share = if budget > 0 {
                        (used as f32 / budget as f32).min(1.0)
                    } else {
                        0.0
                    };
                    let fill = if over || share > 0.95 { p.bad } else { p.value };
                    out.push(Item::Line {
                        label: t("hud.label.vram").to_owned(),
                        bits: vec![
                            Bit::Value(
                                format!("{:.1}", gb(used)),
                                if over { p.bad } else { p.value },
                            ),
                            unit(&format!("/ {:.1} GB", gb(budget))),
                        ],
                        meter: (!bar).then(|| Meter {
                            parts: vec![(share, fill)],
                        }),
                    });
                }
                None => out.push(line(t("hud.label.vram"), missing())),
            },
            Widget::VramPools if !bar => {
                let scale = s
                    .vram
                    .map_or(0, |(used, budget)| used.max(budget))
                    .max(s.pools.iter().map(|p| p.1).sum())
                    .max(1);
                let parts = s
                    .pools
                    .iter()
                    .map(|(_, bytes, colour)| (*bytes as f32 / scale as f32, *colour))
                    .collect();
                let mut rows: Vec<(String, String, [u8; 3])> = s
                    .pools
                    .iter()
                    .take(5)
                    .map(|(name, bytes, colour)| (name.clone(), size(*bytes), *colour))
                    .collect();
                let rest: u64 = s.pools.iter().skip(5).map(|p| p.1).sum();
                if rest > 0 {
                    rows.push((t("perf.smaller_pools").to_owned(), size(rest), p.label));
                }
                out.push(Item::Pools {
                    meter: Meter { parts },
                    rows,
                });
            }
            Widget::VramPools => {}
            Widget::Ram => {
                let commit = s.commit.map_or_else(missing, |b| {
                    vec![value(format!("{:.1}", gb(b))), unit("GB")]
                });
                if bar {
                    out.push(line(t("hud.label.ram"), commit));
                } else {
                    out.push(line(t("hud.label.commit"), commit));
                    if let Some((used, total)) = s.ram {
                        out.push(line(
                            t("hud.label.ram"),
                            vec![
                                value(format!("{:.1}", gb(used))),
                                unit(&format!("/ {:.0} GB", gb(total))),
                            ],
                        ));
                    }
                }
            }
            Widget::Upscaler => out.push(line(
                t("hud.label.upscaler"),
                match s.upscaler {
                    Some((name, scale)) => vec![value(name.to_owned()), unit(mode(scale))],
                    None => vec![Bit::Value(t("hud.value.native").to_owned(), p.label)],
                },
            )),
            Widget::FrameGen => out.push(line(
                t("hud.label.fg"),
                match s.generation {
                    (n, name) if n > 1 => vec![value(format!("{n}x")), unit(name)],
                    _ => vec![Bit::Value(t("hud.value.off").to_owned(), p.label)],
                },
            )),
            Widget::Resolution => out.push(line(
                t("hud.label.resolution"),
                match s.render {
                    Some(((rw, rh), (ow, oh))) => vec![
                        value(format!("{rw}\u{d7}{rh}")),
                        unit(&format!("\u{2192} {ow}\u{d7}{oh}")),
                    ],
                    None => vec![value(format!("{}\u{d7}{}", s.output.0, s.output.1))],
                },
            )),
            Widget::Pipelines => out.push(line(
                t("hud.label.pipelines"),
                match s.pipelines {
                    Some((made, making, queued)) => {
                        let mut bits = vec![value(made.to_string())];
                        if making + queued > 0 {
                            bits.push(Bit::Value(format!("+{}", making + queued), p.accent));
                            bits.push(unit(t("hud.label.compiling")));
                        }
                        bits
                    }
                    None => missing(),
                },
            )),
            Widget::Copied => out.push(line(
                t("hud.label.copied"),
                match s.copied_mb {
                    Some(mb) => vec![value(tenth(mb)), unit("MB/frame")],
                    None => missing(),
                },
            )),
            Widget::Clock => out.push(line(
                t("hud.label.clock"),
                match s.clock {
                    Some((h, m)) => vec![value(format!("{h:02}:{m:02}"))],
                    None => missing(),
                },
            )),
        }
    }
    out
}

/// Sizes of the reference (1080 lines, 100 %), in its pixels.
mod px {
    pub const LABEL: f32 = 12.5;
    pub const VALUE: f32 = 14.5;
    pub const UNIT: f32 = 11.0;
    pub const BIG: f32 = 30.0;
    pub const BAR_BIG: f32 = 18.0;
    pub const PAD: f32 = 12.0;
    pub const ROW: f32 = 20.0;
    pub const HEAD: f32 = 40.0;
    pub const HEADER: f32 = 22.0;
    pub const GRAPH: f32 = 46.0;
    pub const METER: f32 = 4.0;
    pub const BAR_H: f32 = 30.0;
    pub const SPARK_W: f32 = 84.0;
    pub const MIN_W: f32 = 196.0;
    pub const ACCENT: f32 = 3.0;
}

/// The figures' and labels' sizes and weights: (size before scaling, weight).
const LABEL: (f32, i32) = (px::LABEL, 400);
const VALUE: (f32, i32) = (px::VALUE, 600);
const UNIT: (f32, i32) = (px::UNIT, 400);

/// Text laid out on one canvas: measured with it, then drawn with its middle at a height.
struct Pen<'a> {
    c: &'a mut Canvas,
    k: f32,
}

impl Pen<'_> {
    fn width(&mut self, text: &str, (size, weight): (f32, i32)) -> f32 {
        if text.is_empty() {
            0.0
        } else {
            self.c.measure(size * self.k, weight, text)
        }
    }

    /// `text` with its middle at `mid`; its width.
    fn draw(
        &mut self,
        x: f32,
        mid: f32,
        text: &str,
        (size, weight): (f32, i32),
        colour: [u8; 3],
    ) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let size = size * self.k;
        // (As the small panel: the figures are drawn larger than asked, `canvas::FIGURES`, and
        // Bahnschrift sits a little lower in its cell.)
        let (drawn, lift) = if weight >= 600 {
            (
                if size <= 18.0 * self.k {
                    size * FIGURES
                } else {
                    size
                },
                1.5 * self.k,
            )
        } else {
            (size, 0.0)
        };
        self.c.text(
            x,
            mid - lift - drawn * 0.62,
            size,
            weight,
            colour,
            1.0,
            Align::Left,
            text,
        )
    }

    fn bits_width(&mut self, bits: &[Bit]) -> f32 {
        let mut w = 0.0;
        for (i, b) in bits.iter().enumerate() {
            if i > 0 {
                w += 3.0 * self.k;
            }
            w += match b {
                Bit::Value(v, _) => self.width(v, VALUE),
                Bit::Unit(u) => self.width(u, UNIT),
            };
        }
        w
    }

    fn draw_bits(&mut self, mut x: f32, mid: f32, bits: &[Bit], label: [u8; 3]) -> f32 {
        let start = x;
        for (i, b) in bits.iter().enumerate() {
            if i > 0 {
                x += 3.0 * self.k;
            }
            x += match b {
                Bit::Value(v, colour) => self.draw(x, mid, v, VALUE, *colour),
                Bit::Unit(u) => self.draw(x, mid + 0.5 * self.k, u, UNIT, label),
            };
        }
        x - start
    }
}

/// The reference's pixels at an output `height` lines high and `scale` percent.
pub(super) fn scale_for(height: u32, scale: u16) -> f32 {
    ((height as f32 / 1080.0).max(0.5) * f32::from(scale) / 100.0).clamp(0.3, 6.0)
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
    let lay = |k: f32| {
        let mut measure = Canvas::new(1, 1);
        measure.k = k;
        let mut pen = Pen { c: &mut measure, k };
        if bar {
            lay_bar(&mut pen, &items, c)
        } else {
            lay_panel(&mut pen, &items, c)
        }
    };
    let mut k = scale_for(output.1, c.scale);
    let (mut w, mut h, mut layout) = lay(k);
    // Kept on the output (the overlay draws nothing that does not fit): made smaller as needed.
    let room = (output.0 as f32 * 0.96, output.1 as f32 * 0.96);
    // (Text does not shrink quite in step with the scale: a few tries.)
    for _ in 0..4 {
        if w <= room.0 && h <= room.1 {
            break;
        }
        k *= (room.0 / w).min(room.1 / h) * 0.98;
        (w, h, layout) = lay(k);
    }
    let (w, h) = (
        (w.ceil() as u32).clamp(8, 4096),
        (h.ceil() as u32).clamp(8, 4096),
    );
    let mut canvas = Canvas::new(w, h);
    canvas.k = k;
    ground(&mut canvas, c, &p, k, bar);
    let mut pen = Pen { c: &mut canvas, k };
    if bar {
        draw_bar(&mut pen, &items, &layout, s, c, &p, h as f32);
    } else {
        draw_panel(&mut pen, &items, &layout, s, c, &p, w as f32);
    }
    let surface = Surface {
        w,
        h,
        px: &mut canvas.px,
    };
    Some((w, h, surface.straight()))
}

/// The ground, its border and the accent bar.
fn ground(canvas: &mut Canvas, c: &Config, p: &Palette, k: f32, bar: bool) {
    let (w, h) = (canvas.w as f32, canvas.h as f32);
    let shape = Rect::new(0.0, 0.0, w, h, f32::from(c.radius) * k);
    let mut s = Surface {
        w: canvas.w,
        h: canvas.h,
        px: &mut canvas.px,
    };
    let Some((top, bottom)) = p.ground else {
        return;
    };
    let alpha = c.ground_opacity();
    if alpha > 0.0 {
        s.fill(shape, top, bottom, alpha, None);
    }
    if let Some(border) = p.border {
        s.outline(shape, k.max(1.0), border, 0.9);
    }
    if c.accent_bar {
        let accent = if bar {
            Rect::new(0.0, 0.0, px::ACCENT * k, h, 0.0)
        } else {
            Rect::new(0.0, 0.0, w, (px::ACCENT * k * 0.8).max(2.0), 0.0)
        };
        s.fill(accent, p.accent, p.accent, 1.0, Some(shape));
    }
}

/// Where a panel's rows go: each row's top and height.
type Layout = Vec<(f32, f32)>;

/// The header's height when it shows.
fn header(c: &Config) -> f32 {
    if c.header { px::HEADER } else { 0.0 }
}

fn item_height(item: &Item) -> f32 {
    match item {
        Item::Head { .. } => px::HEAD,
        Item::Line { meter: Some(_), .. } => px::ROW + px::METER + 3.0,
        Item::Line { .. } => px::ROW,
        Item::Graph => px::GRAPH + 6.0,
        Item::Pools { rows, .. } => 10.0 + rows.len() as f32 * 18.0,
    }
}

fn lay_panel(pen: &mut Pen, items: &[Item], c: &Config) -> (f32, f32, Layout) {
    let k = pen.k;
    let top_pad = if c.accent_bar { 9.0 } else { 7.0 };
    let mut y = (top_pad + header(c)) * k;
    let mut width = px::MIN_W * k;
    if c.header {
        width = width.max(
            pen.width("VICTORYX", (11.0, 600))
                + pen.width(preset_name(c.preset), (10.0, 400))
                + 40.0 * k,
        );
    }
    let mut layout = Vec::new();
    for item in items {
        let h = item_height(item) * k;
        layout.push((y, h));
        y += h;
        let need = match item {
            Item::Head { fps, shown, .. } => {
                let mut w =
                    pen.width(fps, (px::BIG, 600)) + 6.0 * k + pen.width(t("hud.label.fps"), LABEL);
                if let Some(shown) = shown {
                    w += 16.0 * k
                        + pen.width(t("hud.label.fg_short"), UNIT)
                        + 3.0 * k
                        + pen.width(shown, VALUE);
                }
                w
            }
            Item::Line { label, bits, .. } => {
                pen.width(label, LABEL) + 16.0 * k + pen.bits_width(bits)
            }
            Item::Graph => 0.0,
            Item::Pools { rows, .. } => rows
                .iter()
                .map(|(name, size, _)| {
                    12.0 * k
                        + pen.width(name, (11.5, 400))
                        + 16.0 * k
                        + pen.width(size, (12.5, 600))
                })
                .fold(0.0, f32::max),
        };
        width = width.max(need + 2.0 * px::PAD * k);
    }
    (width, y + 8.0 * k, layout)
}

#[allow(clippy::too_many_arguments)]
fn draw_panel(
    pen: &mut Pen,
    items: &[Item],
    layout: &Layout,
    s: &Snapshot,
    c: &Config,
    p: &Palette,
    width: f32,
) {
    let k = pen.k;
    let (left, right) = (px::PAD * k, width - px::PAD * k);
    if c.header {
        let top = if c.accent_bar { 9.0 } else { 7.0 } * k;
        let mid = top + px::HEADER * k / 2.0 - 1.0 * k;
        pen.draw(left, mid, "VICTORYX", (11.0, 600), p.accent);
        let name = preset_name(c.preset).to_uppercase();
        let nw = pen.width(&name, (10.0, 400));
        pen.draw(right - nw, mid, &name, (10.0, 400), p.label);
        let rule = top + px::HEADER * k - 3.0 * k;
        let mut surface = Surface {
            w: pen.c.w,
            h: pen.c.h,
            px: &mut pen.c.px,
        };
        surface.fill(
            Rect::new(left, rule, right, rule + k.max(1.0), 0.0),
            p.track,
            p.track,
            0.9,
            None,
        );
    }
    for (item, &(top, height)) in items.iter().zip(layout) {
        match item {
            Item::Head { fps, colour, shown } => {
                let mid = top + height / 2.0;
                let x = left + pen.draw(left, mid, fps, (px::BIG, 600), *colour) + 6.0 * k;
                pen.draw(x, mid + 5.0 * k, t("hud.label.fps"), LABEL, p.label);
                if let Some(shown) = shown {
                    let bits = [
                        Bit::Unit(t("hud.label.fg_short").to_owned()),
                        Bit::Value(shown.clone(), p.value),
                    ];
                    let bw = pen.bits_width(&bits);
                    pen.draw_bits(right - bw, mid + 4.0 * k, &bits, p.label);
                }
            }
            Item::Line { label, bits, meter } => {
                let mid = top + px::ROW * k / 2.0;
                pen.draw(left, mid, label, LABEL, p.label);
                let bw = pen.bits_width(bits);
                pen.draw_bits(right - bw, mid, bits, p.label);
                if let Some(m) = meter {
                    let y = top + (px::ROW + 1.0) * k;
                    meter_bar(pen, m, (left, y, right, y + px::METER * k), p);
                }
            }
            Item::Graph => graph(
                pen,
                s,
                c,
                p,
                (left, top + 3.0 * k, right, top + height - 3.0 * k),
                true,
            ),
            Item::Pools { meter, rows } => {
                meter_bar(pen, meter, (left, top + 1.0 * k, right, top + 7.0 * k), p);
                for (i, (name, size, colour)) in rows.iter().enumerate() {
                    let mid = top + (10.0 + 18.0 * i as f32 + 9.0) * k;
                    let mut surface = Surface {
                        w: pen.c.w,
                        h: pen.c.h,
                        px: &mut pen.c.px,
                    };
                    let r = 3.0 * k;
                    surface.fill(
                        Rect::new(left, mid - r, left + 2.0 * r, mid + r, r),
                        *colour,
                        *colour,
                        1.0,
                        None,
                    );
                    pen.draw(left + 12.0 * k, mid, name, (11.5, 400), p.label);
                    let sw = pen.width(size, (12.5, 600));
                    pen.draw(right - sw, mid, size, (12.5, 600), p.value);
                }
            }
        }
    }
}

/// A meter's track and parts in `(x0, y0, x1, y1)`.
fn meter_bar(pen: &mut Pen, m: &Meter, (x0, y0, x1, y1): (f32, f32, f32, f32), p: &Palette) {
    let r = (y1 - y0) / 2.0;
    let track = Rect::new(x0, y0, x1, y1, r);
    let mut s = Surface {
        w: pen.c.w,
        h: pen.c.h,
        px: &mut pen.c.px,
    };
    s.fill(track, p.track, p.track, 0.85, None);
    let mut at = x0;
    for &(share, colour) in &m.parts {
        let end = (at + share.clamp(0.0, 1.0) * (x1 - x0)).min(x1);
        if end > at {
            s.fill(
                Rect::new(at, y0, end, y1, 0.0),
                colour,
                colour,
                0.95,
                Some(track),
            );
        }
        at = end;
    }
}

/// The frame-time graph in `(x0, y0, x1, y1)`: a faint track, the target's frame time dashed,
/// the frames' times as a filled line, the hitches (half again as long as the median) in the bad
/// colour. Its top is half again the slowest tenth's time (at least the target's and a half): a
/// hitch past it is cut, and the steady frames keep the graph's height.
#[allow(clippy::too_many_arguments)]
fn graph(
    pen: &mut Pen,
    s: &Snapshot,
    c: &Config,
    p: &Palette,
    (x0, y0, x1, y1): (f32, f32, f32, f32),
    labels: bool,
) {
    let k = pen.k;
    let target = 1000.0 / f32::from(c.fps_target.max(1));
    let mut sorted = s.graph.clone();
    sorted.sort_by(f32::total_cmp);
    let at = |q: f32| {
        sorted
            .get(((sorted.len() as f32 - 1.0) * q) as usize)
            .copied()
            .unwrap_or(0.0)
    };
    let median = at(0.5);
    let top = (at(0.9) * 1.5).max(target * 1.5).max(4.0);
    let y_of = |ms: f32| y1 - (ms / top).clamp(0.0, 1.0) * (y1 - y0);
    let spike = if c.colors { p.bad } else { p.accent };
    {
        let mut surface = Surface {
            w: pen.c.w,
            h: pen.c.h,
            px: &mut pen.c.px,
        };
        surface.fill(
            Rect::new(x0, y0, x1, y1, 3.0 * k),
            p.track,
            p.track,
            0.35,
            None,
        );
        // (The target's line under the frames.)
        surface.dashes(
            x0,
            x1,
            y_of(target),
            k.max(1.0),
            (4.0 * k, 3.0 * k),
            p.accent,
            0.75,
        );
        let n = s.graph.len();
        if n > 1 {
            let step = (x1 - x0) / (n - 1) as f32;
            for (i, &ms) in s.graph.iter().enumerate() {
                let x = x0 + i as f32 * step;
                let colour = if ms > 1.5 * median { spike } else { p.value };
                surface.fill(
                    Rect::new(x - step / 2.0, y_of(ms), x + step / 2.0, y1, 0.0),
                    colour,
                    colour,
                    0.12,
                    None,
                );
            }
            for (i, pair) in s.graph.windows(2).enumerate() {
                let (a, b) = (pair[0], pair[1]);
                let colour = if b > 1.5 * median || a > 1.5 * median {
                    spike
                } else {
                    p.value
                };
                let xa = x0 + i as f32 * step;
                surface.line((xa, y_of(a)), (xa + step, y_of(b)), 1.3 * k, colour, 0.95);
            }
        }
    }
    if !labels {
        return;
    }
    // The scale's top at the left, and what the dashed line is at the right after a dash of it.
    let mid = y0 + 6.5 * k;
    pen.draw(
        x0 + 3.0 * k,
        mid,
        &format!("{} ms", tenth(top)),
        (9.5, 400),
        p.label,
    );
    let label = format!("{} fps", c.fps_target);
    let lw = pen.width(&label, (9.5, 400));
    let lx = x1 - lw - 2.0 * k;
    pen.draw(lx, mid, &label, (9.5, 400), p.label);
    let mut surface = Surface {
        w: pen.c.w,
        h: pen.c.h,
        px: &mut pen.c.px,
    };
    surface.dashes(
        lx - 10.0 * k,
        lx - 3.0 * k,
        mid,
        k.max(1.0),
        (3.0 * k, 1.5 * k),
        p.accent,
        0.9,
    );
}

/// Where a bar's cells go: each cell's left and width.
fn lay_bar(pen: &mut Pen, items: &[Item], c: &Config) -> (f32, f32, Layout) {
    let k = pen.k;
    let mut x = (px::PAD - 2.0 + if c.accent_bar { px::ACCENT } else { 0.0 }) * k;
    let gap = 18.0 * k;
    let mut layout = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            x += gap;
        }
        let w = match item {
            Item::Head { fps, shown, .. } => {
                let mut w = pen.width(fps, (px::BAR_BIG, 600))
                    + 4.0 * k
                    + pen.width(t("hud.label.fps"), UNIT);
                if let Some(shown) = shown {
                    w += 8.0 * k
                        + pen.width(t("hud.label.fg_short"), UNIT)
                        + 3.0 * k
                        + pen.width(shown, VALUE);
                }
                w
            }
            Item::Line { label, bits, .. } => {
                pen.width(label, UNIT) + 5.0 * k + pen.bits_width(bits)
            }
            Item::Graph => px::SPARK_W * k,
            Item::Pools { .. } => 0.0,
        };
        layout.push((x, w));
        x += w;
    }
    (x + (px::PAD - 2.0) * k, px::BAR_H * k, layout)
}

#[allow(clippy::too_many_arguments)]
fn draw_bar(
    pen: &mut Pen,
    items: &[Item],
    layout: &Layout,
    s: &Snapshot,
    c: &Config,
    p: &Palette,
    height: f32,
) {
    let k = pen.k;
    let mid = height / 2.0;
    for (i, (item, &(x, w))) in items.iter().zip(layout).enumerate() {
        if i > 0 {
            let at = x - 9.0 * k;
            let mut surface = Surface {
                w: pen.c.w,
                h: pen.c.h,
                px: &mut pen.c.px,
            };
            surface.fill(
                Rect::new(at, mid - 7.0 * k, at + k.max(1.0), mid + 7.0 * k, 0.0),
                p.track,
                p.track,
                0.9,
                None,
            );
        }
        match item {
            Item::Head { fps, colour, shown } => {
                let mut at = x + pen.draw(x, mid, fps, (px::BAR_BIG, 600), *colour) + 4.0 * k;
                at += pen.draw(at, mid + 1.0 * k, t("hud.label.fps"), UNIT, p.label);
                if let Some(shown) = shown {
                    let bits = [
                        Bit::Unit(t("hud.label.fg_short").to_owned()),
                        Bit::Value(shown.clone(), p.value),
                    ];
                    pen.draw_bits(at + 8.0 * k, mid, &bits, p.label);
                }
            }
            Item::Line { label, bits, .. } => {
                let at = x + pen.draw(x, mid + 0.5 * k, label, UNIT, p.label) + 5.0 * k;
                pen.draw_bits(at, mid, bits, p.label);
            }
            Item::Graph => graph(
                pen,
                s,
                c,
                p,
                (x, mid - 9.0 * k, x + w, mid + 9.0 * k),
                false,
            ),
            Item::Pools { .. } => {}
        }
    }
}
