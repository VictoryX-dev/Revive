//! The performance HUD's options (F9): which metrics it shows and in what order, its presets,
//! where it sits and how it looks. Kept as `hud_*` keys in the menu's own file
//! (`menu_style.ini`, written by the F10 menu and the launcher), given to the runtime at its start
//! in one variable, `VICTORYX_HUD` (`key=value;key=value`, the keys without their `hud_`), by
//! `revive-runtime run`.
//!
//! Plain data and parsing only, with no dependency but `std`: the launcher compiles this file as
//! it is (`launcher/src/hud.rs`), so the launcher, the menu and the HUD read the same keys, values,
//! defaults and presets, and place the HUD by the same arithmetic ([`place`]).

/// A metric (or a part) the HUD can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Widget {
    /// The title's frame rate over the last second (with frame generation, the rate shown too).
    Fps,
    /// The mean frame time over the last second.
    FrameTime,
    /// The mean rate of the slowest hundredth of the last minute's frames.
    Low1,
    /// The same of the slowest thousandth.
    Low01,
    /// The lowest, mean and highest rate over the last minute.
    MinMaxAvg,
    /// The last frames' times as a graph, with a line at the target's frame time.
    Graph,
    /// How busy the card is (its own clock) and the time that makes of a frame.
    Gpu,
    /// The PC's processor load and the layer's time preparing a frame's submissions.
    Cpu,
    /// The card's memory in use and the budget the system gives the process.
    Vram,
    /// The card's memory by the layer's pools.
    VramPools,
    /// The process's committed memory and the PC's memory in use.
    Ram,
    /// The upscaler answering and its mode.
    Upscaler,
    /// Frame generation: frames shown per title frame and whose.
    FrameGen,
    /// The render size and the output size.
    Resolution,
    /// Host pipelines made and being made.
    Pipelines,
    /// Title memory a frame copies.
    Copied,
    /// The time of day.
    Clock,
    /// Hitches a minute: frames more than twice as long as the median.
    Hitches,
    /// Frame pacing: the share of frames within 2 ms of the median, and the frame times' spread.
    Pacing,
}

use Widget::*;

impl Widget {
    pub const ALL: [Widget; 19] = [
        Fps, FrameTime, Low1, Low01, MinMaxAvg, Graph, Gpu, Cpu, Vram, VramPools, Ram, Upscaler,
        FrameGen, Resolution, Pipelines, Copied, Clock, Hitches, Pacing,
    ];

    /// Its name in `hud_widgets`.
    pub fn key(self) -> &'static str {
        match self {
            Fps => "fps",
            FrameTime => "frametime",
            Low1 => "low1",
            Low01 => "low01",
            MinMaxAvg => "minmaxavg",
            Graph => "graph",
            Gpu => "gpu",
            Cpu => "cpu",
            Vram => "vram",
            VramPools => "vram_pools",
            Ram => "ram",
            Upscaler => "upscaler",
            FrameGen => "fg",
            Resolution => "resolution",
            Pipelines => "pipelines",
            Copied => "copied",
            Hitches => "hitches",
            Pacing => "pacing",
            Clock => "clock",
        }
    }

    /// Its English name (the launcher's lists; the runtime's labels are the locales').
    pub fn name(self) -> &'static str {
        match self {
            Fps => "Frame rate (FPS)",
            FrameTime => "Frame time (ms)",
            Low1 => "1% low",
            Low01 => "0.1% low",
            MinMaxAvg => "Min / avg / max FPS",
            Graph => "Frame-time graph",
            Gpu => "GPU load and time",
            Cpu => "CPU load and submit time",
            Vram => "VRAM use / budget",
            VramPools => "VRAM by pool",
            Ram => "RAM and commit",
            Upscaler => "Upscaler and mode",
            FrameGen => "Frame generation",
            Resolution => "Resolution (render → output)",
            Pipelines => "Pipeline compiles",
            Copied => "Memory copied per frame",
            Hitches => "Hitches per minute",
            Pacing => "Frame pacing",
            Clock => "Clock",
        }
    }

    pub fn parse(text: &str) -> Option<Widget> {
        let t = text.trim().to_ascii_lowercase();
        Some(match t.as_str() {
            "fps" | "framerate" | "frame_rate" => Fps,
            "frametime" | "frame_time" | "ms" => FrameTime,
            "low1" | "1%" | "1%low" | "low" => Low1,
            "low01" | "0.1%" | "0.1%low" => Low01,
            "minmaxavg" | "minmax" | "min_max_avg" => MinMaxAvg,
            "graph" | "frametimes" => Graph,
            "gpu" => Gpu,
            "cpu" => Cpu,
            "vram" => Vram,
            "vram_pools" | "pools" => VramPools,
            "ram" | "commit" | "memory" => Ram,
            "upscaler" => Upscaler,
            "fg" | "framegen" | "frame_generation" => FrameGen,
            "resolution" | "res" => Resolution,
            "pipelines" | "shaders" | "compiles" => Pipelines,
            "copied" | "copy" => Copied,
            "hitches" | "stutter" => Hitches,
            "pacing" | "consistency" => Pacing,
            "clock" | "time" => Clock,
            _ => return None,
        })
    }
}

/// A list of widgets as `hud_widgets` keeps it: their keys, commas between.
pub fn widgets_text(widgets: &[Widget]) -> String {
    widgets
        .iter()
        .map(|w| w.key())
        .collect::<Vec<_>>()
        .join(",")
}

/// A `hud_widgets` value: the widgets it names in its order, each once; unknown names are passed
/// over. None when it names none.
pub fn parse_widgets(text: &str) -> Option<Vec<Widget>> {
    let mut out: Vec<Widget> = Vec::new();
    for w in text.split([',', ' ', '+', '|']).filter_map(Widget::parse) {
        if !out.contains(&w) {
            out.push(w);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// A set of widgets with its own layout; `Custom` is the user's own list (`hud_widgets`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Preset {
    Minimal,
    Compact,
    Standard,
    Detailed,
    Benchmark,
    Custom,
}

const MINIMAL: &[Widget] = &[Fps];
const COMPACT: &[Widget] = &[Fps, FrameTime, Low1];
const STANDARD: &[Widget] = &[
    Fps, FrameTime, Graph, Low1, Low01, Gpu, Cpu, Vram, Ram, Upscaler, FrameGen,
];
const DETAILED: &[Widget] = &[
    Fps, FrameTime, Graph, Low1, Low01, MinMaxAvg, Gpu, Cpu, Copied, Vram, VramPools, Ram, Hitches,
    Pacing, Upscaler, FrameGen, Resolution, Pipelines, Clock,
];
const BENCHMARK: &[Widget] = &[
    Fps, FrameTime, Graph, Low1, Low01, MinMaxAvg, Hitches, Pacing,
];

impl Preset {
    pub const ALL: [Preset; 6] = [
        Preset::Minimal,
        Preset::Compact,
        Preset::Standard,
        Preset::Detailed,
        Preset::Benchmark,
        Preset::Custom,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Preset::Minimal => "minimal",
            Preset::Compact => "compact",
            Preset::Standard => "standard",
            Preset::Detailed => "detailed",
            Preset::Benchmark => "benchmark",
            Preset::Custom => "custom",
        }
    }

    /// Its English name (the launcher's).
    pub fn name(self) -> &'static str {
        match self {
            Preset::Minimal => "Minimal",
            Preset::Compact => "Compact",
            Preset::Standard => "Standard",
            Preset::Detailed => "Detailed",
            Preset::Benchmark => "Benchmark",
            Preset::Custom => "Custom",
        }
    }

    pub fn parse(text: &str) -> Option<Preset> {
        let t = text.trim().to_ascii_lowercase();
        Preset::ALL
            .into_iter()
            .find(|p| p.key() == t)
            .or(match t.as_str() {
                "full" | "all" | "everything" => Some(Preset::Detailed),
                "default" => Some(Preset::Standard),
                "bench" => Some(Preset::Benchmark),
                "fps" => Some(Preset::Minimal),
                "own" | "user" => Some(Preset::Custom),
                _ => None,
            })
    }

    /// Its widgets in their order (the user's own list for `Custom`, which is [`Config::widgets`]).
    pub fn widgets(self) -> &'static [Widget] {
        match self {
            Preset::Minimal => MINIMAL,
            Preset::Compact => COMPACT,
            Preset::Standard | Preset::Custom => STANDARD,
            Preset::Detailed => DETAILED,
            Preset::Benchmark => BENCHMARK,
        }
    }

    /// The layout `auto` takes with it: a bar for the one-line presets, else a panel.
    pub fn orientation(self) -> Orientation {
        match self {
            Preset::Minimal | Preset::Compact => Orientation::Horizontal,
            _ => Orientation::Vertical,
        }
    }

    /// The next preset (Shift+F9).
    pub fn next(self) -> Preset {
        let i = Preset::ALL.iter().position(|&p| p == self).unwrap_or(0);
        Preset::ALL[(i + 1) % Preset::ALL.len()]
    }
}

/// Where on the output the HUD is held: a corner, the middle of an edge, or the middle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Anchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl Anchor {
    pub const ALL: [Anchor; 9] = [
        Anchor::TopLeft,
        Anchor::Top,
        Anchor::TopRight,
        Anchor::Left,
        Anchor::Center,
        Anchor::Right,
        Anchor::BottomLeft,
        Anchor::Bottom,
        Anchor::BottomRight,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Anchor::TopLeft => "top-left",
            Anchor::Top => "top",
            Anchor::TopRight => "top-right",
            Anchor::Left => "left",
            Anchor::Center => "center",
            Anchor::Right => "right",
            Anchor::BottomLeft => "bottom-left",
            Anchor::Bottom => "bottom",
            Anchor::BottomRight => "bottom-right",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Anchor::TopLeft => "Top left",
            Anchor::Top => "Top",
            Anchor::TopRight => "Top right",
            Anchor::Left => "Left",
            Anchor::Center => "Centre",
            Anchor::Right => "Right",
            Anchor::BottomLeft => "Bottom left",
            Anchor::Bottom => "Bottom",
            Anchor::BottomRight => "Bottom right",
        }
    }

    pub fn parse(text: &str) -> Option<Anchor> {
        let t = text.trim().to_ascii_lowercase().replace(['_', ' '], "-");
        Anchor::ALL
            .into_iter()
            .find(|a| a.key() == t)
            .or(match t.as_str() {
                "topleft" | "tl" => Some(Anchor::TopLeft),
                "top-center" | "top-centre" | "top-middle" => Some(Anchor::Top),
                "topright" | "tr" => Some(Anchor::TopRight),
                "middle-left" | "center-left" | "centre-left" => Some(Anchor::Left),
                "middle" | "centre" => Some(Anchor::Center),
                "middle-right" | "center-right" | "centre-right" => Some(Anchor::Right),
                "bottomleft" | "bl" => Some(Anchor::BottomLeft),
                "bottom-center" | "bottom-centre" | "bottom-middle" => Some(Anchor::Bottom),
                "bottomright" | "br" => Some(Anchor::BottomRight),
                _ => None,
            })
    }

    /// Its column and row: 0 left (top), 1 middle, 2 right (bottom).
    pub fn cell(self) -> (u8, u8) {
        let i = Anchor::ALL.iter().position(|&a| a == self).unwrap_or(0) as u8;
        (i % 3, i / 3)
    }

    pub fn from_cell(column: u8, row: u8) -> Anchor {
        Anchor::ALL[usize::from(row.min(2) * 3 + column.min(2))]
    }
}

/// Where a box `size` goes on an output `output` held at `anchor`: `margin` in from the edges it
/// is held against (centred on the others), then moved by `offset` (right and down), and kept
/// on the output (at its edge where it does not fit).
pub fn place(
    anchor: Anchor,
    offset: (i32, i32),
    size: (u32, u32),
    output: (u32, u32),
    margin: u32,
) -> (u32, u32) {
    let (column, row) = anchor.cell();
    let along = |cell: u8, size: u32, room: u32, offset: i32| -> u32 {
        let room = i64::from(room.saturating_sub(size));
        let margin = i64::from(margin).min(room);
        let base = match cell {
            0 => margin,
            1 => room / 2,
            _ => room - margin,
        };
        (base + i64::from(offset)).clamp(0, room) as u32
    };
    (
        along(column, size.0, output.0, offset.0),
        along(row, size.1, output.1, offset.1),
    )
}

/// A bar across (one line) or a panel down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Orientation {
    /// The preset's own.
    Auto,
    Horizontal,
    Vertical,
}

impl Orientation {
    pub const ALL: [Orientation; 3] = [
        Orientation::Auto,
        Orientation::Horizontal,
        Orientation::Vertical,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Orientation::Auto => "auto",
            Orientation::Horizontal => "horizontal",
            Orientation::Vertical => "vertical",
        }
    }

    pub fn parse(text: &str) -> Option<Orientation> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" | "preset" => Some(Orientation::Auto),
            "horizontal" | "bar" | "row" | "h" => Some(Orientation::Horizontal),
            "vertical" | "panel" | "column" | "v" => Some(Orientation::Vertical),
            _ => None,
        }
    }
}

/// A colour theme: the ground, the text and the accent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Theme {
    /// ReVIve's own: near black, white figures, the brand red (`victoryx` before the rename
    /// reads as it too).
    Revive,
    /// Grey, its accent white.
    Graphite,
    /// Black and white, solid, brighter state colours.
    Contrast,
    /// No ground: the text alone, with its shadow.
    Text,
    /// The r6 panels' wine and brown grounds.
    Wine,
    Brown,
}

/// What a theme paints with (sRGB).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// The ground's colour at its top and its bottom; none for the text alone.
    pub ground: Option<([u8; 3], [u8; 3])>,
    /// A thin line around the ground.
    pub border: Option<[u8; 3]>,
    /// The least opacity of the ground (the high-contrast theme's stays solid).
    pub least_opacity: u8,
    pub value: [u8; 3],
    pub label: [u8; 3],
    pub accent: [u8; 3],
    /// Graph and meter tracks.
    pub track: [u8; 3],
    /// At or above the target, under it, and under the warning's rate.
    pub good: [u8; 3],
    pub warn: [u8; 3],
    pub bad: [u8; 3],
}

/// ReVIve's accent, Alizarin Cherry #F42A42 (the Nordic Slate & Cherry palette's; `overlay::brand::RED`,
/// the accent "red"). A literal:
/// the launcher compiles this file on its own, where `overlay::brand` does not exist; a test in
/// `overlay::brand` keeps the two equal.
pub const BRAND: [u8; 3] = [0xF4, 0x2A, 0x42];

impl Theme {
    pub const ALL: [Theme; 6] = [
        Theme::Revive,
        Theme::Graphite,
        Theme::Contrast,
        Theme::Text,
        Theme::Wine,
        Theme::Brown,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Theme::Revive => "revive",
            Theme::Graphite => "graphite",
            Theme::Contrast => "contrast",
            Theme::Text => "text",
            Theme::Wine => "wine",
            Theme::Brown => "brown",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Theme::Revive => "ReVIve red",
            Theme::Graphite => "Graphite mono",
            Theme::Contrast => "High contrast",
            Theme::Text => "Text only (no background)",
            Theme::Wine => "Wine",
            Theme::Brown => "Brown",
        }
    }

    pub fn parse(text: &str) -> Option<Theme> {
        let t = text.trim().to_ascii_lowercase();
        Theme::ALL
            .into_iter()
            .find(|th| th.key() == t)
            .or(match t.as_str() {
                // (`victoryx`: the name before the rename, in older menu files and launchers.)
                "red" | "black" | "default" | "victory" | "victoryx" => Some(Theme::Revive),
                "mono" | "grey" | "gray" => Some(Theme::Graphite),
                "high-contrast" | "high_contrast" | "hc" => Some(Theme::Contrast),
                "transparent" | "text-only" | "none" => Some(Theme::Text),
                _ => None,
            })
    }

    /// The theme's colours. Every theme is a variation of ReVIve's: a dark ground (the overlay
    /// paints it as the launcher's see-through glass, the high-contrast theme's flat) with a thin
    /// border, grey labels, white figures and one accent; green marks what is good, amber what is
    /// near the limit, red what is past it.
    pub fn palette(self) -> Palette {
        let base = Palette {
            // Nordic Slate & Cherry: the panel #131921 down to slate #0B0F14, cool mist edges, primary
            // text #F0F4FA, muted #7E8DA3 labels and units, mint-emerald, amber and cherry states.
            ground: Some(([0x13, 0x19, 0x21], [0x0B, 0x0F, 0x14])),
            border: Some([0x2E, 0x36, 0x42]),
            least_opacity: 0,
            value: [0xF0, 0xF4, 0xFA],
            label: [0x7E, 0x8D, 0xA3],
            accent: BRAND,
            track: [0x24, 0x2C, 0x38],
            good: [0x4E, 0xD4, 0x98],
            warn: [0xF2, 0xB2, 0x4C],
            bad: BRAND,
        };
        match self {
            Theme::Revive => base,
            Theme::Graphite => Palette {
                ground: Some(([42, 42, 45], [36, 36, 39])),
                border: Some([72, 72, 78]),
                label: [170, 170, 176],
                accent: [232, 232, 236],
                track: [64, 64, 70],
                ..base
            },
            Theme::Contrast => Palette {
                ground: Some(([0x0B, 0x0F, 0x14], [0x0B, 0x0F, 0x14])),
                border: Some([0xF0, 0xF4, 0xFA]),
                least_opacity: 95,
                value: [0xF0, 0xF4, 0xFA],
                label: [0xD4, 0xDC, 0xE8],
                accent: BRAND,
                track: [0x4A, 0x55, 0x66],
                good: [0x4E, 0xD4, 0x98],
                warn: [0xFF, 0xC8, 0x3D],
                bad: BRAND,
            },
            Theme::Text => Palette {
                ground: None,
                border: None,
                label: [0xD4, 0xDC, 0xE8],
                track: [0xB6, 0xC2, 0xD4],
                ..base
            },
            Theme::Wine => Palette {
                ground: Some(([58, 10, 22], [52, 9, 20])),
                border: Some([96, 30, 46]),
                label: [214, 176, 182],
                accent: [246, 246, 246],
                track: [92, 34, 48],
                ..base
            },
            Theme::Brown => Palette {
                ground: Some(([48, 30, 17], [44, 27, 15])),
                border: Some([84, 58, 38]),
                label: [214, 190, 166],
                track: [84, 60, 42],
                ..base
            },
        }
    }
}

/// The accent colour: the theme's, or one of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Accent {
    Theme,
    Rgb([u8; 3]),
}

/// The accents offered by name.
pub const ACCENTS: [(&str, [u8; 3]); 5] = [
    ("red", BRAND),
    ("white", [246, 246, 246]),
    ("amber", [245, 176, 40]),
    ("green", [70, 210, 120]),
    ("cyan", [60, 200, 230]),
];

impl Accent {
    pub fn key(self) -> String {
        match self {
            Accent::Theme => "auto".into(),
            Accent::Rgb(c) => match ACCENTS.iter().find(|a| a.1 == c) {
                Some((name, _)) => (*name).into(),
                None => format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]),
            },
        }
    }

    pub fn parse(text: &str) -> Option<Accent> {
        let t = text.trim().to_ascii_lowercase();
        if matches!(t.as_str(), "auto" | "theme" | "default") {
            return Some(Accent::Theme);
        }
        if let Some((_, c)) = ACCENTS.iter().find(|a| a.0 == t) {
            return Some(Accent::Rgb(*c));
        }
        let hex = t.strip_prefix('#').unwrap_or(&t);
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
            return Some(Accent::Rgb([byte(0)?, byte(2)?, byte(4)?]));
        }
        None
    }
}

/// The HUD's options.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub preset: Preset,
    /// The custom preset's widgets, in their order.
    pub widgets: Vec<Widget>,
    pub anchor: Anchor,
    /// Pixels of the output, right and down.
    pub offset: (i32, i32),
    /// Percent, 50 to 200.
    pub scale: u16,
    pub layout: Orientation,
    pub theme: Theme,
    pub accent: Accent,
    /// The ground's opacity in percent (85 by default: dark glass that stays readable over a
    /// bright scene and still lets the game show through).
    pub opacity: u8,
    /// The corners' radius in pixels at 1080 lines and 100 %.
    pub radius: u8,
    /// A thin bar of the accent along the HUD's top (a panel) or its left (a bar).
    pub accent_bar: bool,
    /// The REVIVE header (emblem and wordmark) over a panel.
    pub header: bool,
    /// Frame rates (and times) coloured by the target and the warning's rate.
    pub colors: bool,
    /// The rate the HUD reads as good (green), and the graph's line.
    pub fps_target: u16,
    /// The rate under which it reads as bad (red); none: half the target.
    pub fps_warn: Option<u16>,
    /// How often the figures are made anew, a second.
    pub refresh: u8,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            preset: Preset::Standard,
            widgets: STANDARD.to_vec(),
            anchor: Anchor::TopLeft,
            offset: (0, 0),
            scale: 100,
            layout: Orientation::Auto,
            theme: Theme::Revive,
            accent: Accent::Theme,
            opacity: 85,
            radius: 10,
            accent_bar: true,
            header: true,
            colors: true,
            fps_target: 60,
            fps_warn: None,
            refresh: 4,
        }
    }
}

/// Every option's key (in the menu's file with `hud_` before it), in the order the launcher shows
/// them.
pub const KEYS: [&str; 17] = [
    "preset",
    "widgets",
    "layout",
    "anchor",
    "offset_x",
    "offset_y",
    "scale",
    "theme",
    "accent",
    "opacity",
    "radius",
    "accent_bar",
    "header",
    "colors",
    "fps_target",
    "fps_warn",
    "refresh",
];

/// The ranges of the numeric options: (key, least, most).
pub const RANGES: [(&str, i32, i32); 8] = [
    ("offset_x", -4000, 4000),
    ("offset_y", -4000, 4000),
    ("scale", 50, 200),
    ("opacity", 0, 100),
    ("radius", 0, 24),
    ("fps_target", 10, 1000),
    ("fps_warn", 5, 1000),
    ("refresh", 1, 10),
];

/// `key` without the menu file's `hud_`.
pub fn bare(key: &str) -> &str {
    key.strip_prefix("hud_").unwrap_or(key)
}

/// A number as written: spaces, a `%`, `px`, `fps` or `hz` after it allowed.
fn number(text: &str) -> Option<i32> {
    let t = text.trim().to_ascii_lowercase();
    let t = t
        .trim_end_matches(['%', ' '])
        .trim_end_matches("px")
        .trim_end_matches("fps")
        .trim_end_matches("hz")
        .trim();
    t.parse::<i32>().ok().or_else(|| {
        t.parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| v.round() as i32)
    })
}

fn ranged(key: &str, text: &str) -> Option<i32> {
    let &(_, least, most) = RANGES.iter().find(|r| r.0 == key)?;
    Some(number(text)?.clamp(least, most))
}

fn switch(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn on_off(on: bool) -> String {
    if on { "1" } else { "0" }.into()
}

impl Config {
    /// Sets the option `key` (with or without `hud_`) from its text. False, the option left as it
    /// was, for a key that is not one or a value it does not take; a number past its range is
    /// taken at its end.
    pub fn set(&mut self, key: &str, value: &str) -> bool {
        let key = bare(key.trim());
        let applied = match key {
            "preset" => Preset::parse(value).map(|p| self.preset = p),
            "widgets" => parse_widgets(value).map(|w| self.widgets = w),
            "layout" => Orientation::parse(value).map(|o| self.layout = o),
            "anchor" | "position" => Anchor::parse(value).map(|a| self.anchor = a),
            "offset_x" => ranged(key, value).map(|v| self.offset.0 = v),
            "offset_y" => ranged(key, value).map(|v| self.offset.1 = v),
            "scale" => ranged(key, value).map(|v| self.scale = v as u16),
            "theme" => Theme::parse(value).map(|t| self.theme = t),
            "accent" => Accent::parse(value).map(|a| self.accent = a),
            "opacity" => ranged(key, value).map(|v| self.opacity = v as u8),
            "radius" => ranged(key, value).map(|v| self.radius = v as u8),
            "accent_bar" => switch(value).map(|v| self.accent_bar = v),
            "header" => switch(value).map(|v| self.header = v),
            "colors" | "colours" => switch(value).map(|v| self.colors = v),
            "fps_target" => ranged(key, value).map(|v| self.fps_target = v as u16),
            "fps_warn" => {
                if matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "auto" | "" | "default"
                ) {
                    self.fps_warn = None;
                    Some(())
                } else {
                    ranged(key, value).map(|v| self.fps_warn = Some(v as u16))
                }
            }
            "refresh" => ranged(key, value).map(|v| self.refresh = v as u8),
            _ => None,
        };
        applied.is_some()
    }

    /// The option `key` (with or without `hud_`) as its text is kept; none for a key that is not
    /// one.
    pub fn get(&self, key: &str) -> Option<String> {
        Some(match bare(key.trim()) {
            "preset" => self.preset.key().into(),
            "widgets" => widgets_text(&self.widgets),
            "layout" => self.layout.key().into(),
            "anchor" => self.anchor.key().into(),
            "offset_x" => self.offset.0.to_string(),
            "offset_y" => self.offset.1.to_string(),
            "scale" => self.scale.to_string(),
            "theme" => self.theme.key().into(),
            "accent" => self.accent.key(),
            "opacity" => self.opacity.to_string(),
            "radius" => self.radius.to_string(),
            "accent_bar" => on_off(self.accent_bar),
            "header" => on_off(self.header),
            "colors" => on_off(self.colors),
            "fps_target" => self.fps_target.to_string(),
            "fps_warn" => self
                .fps_warn
                .map_or_else(|| "auto".into(), |v| v.to_string()),
            "refresh" => self.refresh.to_string(),
            _ => return None,
        })
    }

    /// Sets the options a `VICTORYX_HUD` value names (`key=value;key=value`, `hud_` before a
    /// key allowed). The keys taken.
    pub fn apply_spec(&mut self, spec: &str) -> Vec<String> {
        let mut taken = Vec::new();
        for part in spec.split([';', '\n']) {
            if let Some((key, value)) = part.split_once('=')
                && self.set(key, value)
            {
                taken.push(bare(key.trim()).to_owned());
            }
        }
        taken
    }

    /// The options that differ from the defaults as a `VICTORYX_HUD` value.
    pub fn spec(&self) -> String {
        let default = Config::default();
        KEYS.iter()
            .filter_map(|k| {
                let v = self.get(k)?;
                (default.get(k).as_deref() != Some(v.as_str())).then(|| format!("{k}={v}"))
            })
            .collect::<Vec<_>>()
            .join(";")
    }

    /// An r6 option of the panels (`panel_corner`, `panel_scale`, `panel_opacity`,
    /// `panel_color`), as what it became. False for another key.
    pub fn legacy(&mut self, key: &str, value: &str) -> bool {
        match key {
            "panel_corner" => {
                let anchor = match value.trim() {
                    "top-right" | "right" => Anchor::TopRight,
                    "bottom-left" => Anchor::BottomLeft,
                    "bottom-right" => Anchor::BottomRight,
                    _ => Anchor::TopLeft,
                };
                self.anchor = anchor;
                true
            }
            "panel_scale" | "panel_opacity" => self.set(&key["panel_".len()..], value),
            "panel_color" => {
                self.theme = match value.trim() {
                    "graphite" => Theme::Graphite,
                    "wine" => Theme::Wine,
                    "brown" => Theme::Brown,
                    _ => Theme::Revive,
                };
                true
            }
            _ => false,
        }
    }

    /// The widgets shown now: the preset's, or the custom list.
    pub fn widgets_now(&self) -> &[Widget] {
        match self.preset {
            Preset::Custom if !self.widgets.is_empty() => &self.widgets,
            p => p.widgets(),
        }
    }

    /// The layout now: the one asked, or the preset's.
    pub fn orientation_now(&self) -> Orientation {
        match self.layout {
            Orientation::Auto => self.preset.orientation(),
            o => o,
        }
    }

    /// The rate under which figures read as bad.
    pub fn warn_fps(&self) -> u16 {
        self.fps_warn
            .unwrap_or(self.fps_target / 2)
            .min(self.fps_target)
    }

    /// The theme's palette with the accent asked for.
    pub fn palette(&self) -> Palette {
        let mut p = self.theme.palette();
        if let Accent::Rgb(c) = self.accent {
            p.accent = c;
        }
        p
    }

    /// The ground's opacity, 0 to 1 (0 for the text alone).
    pub fn ground_opacity(&self) -> f32 {
        let p = self.theme.palette();
        if p.ground.is_none() {
            return 0.0;
        }
        f32::from(self.opacity.max(p.least_opacity).min(100)) / 100.0
    }
}

/// The r6 key of the menu's file an option (with or without `hud_`) took over, if any: once the
/// option is kept, the old key goes (else it would come back at the next start, read before).
pub fn legacy_key(key: &str) -> Option<&'static str> {
    match bare(key) {
        "anchor" => Some("panel_corner"),
        "scale" => Some("panel_scale"),
        "opacity" => Some("panel_opacity"),
        "theme" => Some("panel_color"),
        _ => None,
    }
}

/// The colour of a rate `fps`: the figures' own (white), amber when it is near the warning's
/// rate (more than a tenth under the target), red under the warning's rate.
pub fn rate_colour(config: &Config, palette: &Palette, fps: f32) -> [u8; 3] {
    if !config.colors || !fps.is_finite() {
        palette.value
    } else if fps + 0.5 < f32::from(config.warn_fps()) {
        palette.bad
    } else if fps + 0.5 < 0.9 * f32::from(config.fps_target) {
        palette.warn
    } else {
        palette.value
    }
}

/// How the HUD is shown at the start, from `VICTORYX_PERF_OVERLAY` (the menu's `perf_overlay`):
/// whether it shows, and the preset it asks for. `mini`/`small` (r6's small panel) asks for the
/// compact preset (the minimal one where `panel_small_detail = 0` took its frame time and 1 % low
/// away); a preset's name asks for that preset; `0`, `off` or nothing hides it; any other value
/// shows the preset chosen.
pub fn start(perf_overlay: &str, small_detail: bool) -> (bool, Option<Preset>) {
    let v = perf_overlay.trim().to_ascii_lowercase();
    match v.as_str() {
        "" | "0" | "off" | "false" | "no" => (false, None),
        "mini" | "small" => (
            true,
            Some(if small_detail {
                Preset::Compact
            } else {
                Preset::Minimal
            }),
        ),
        _ => (
            true,
            Preset::parse(&v).filter(|p| *p != Preset::Standard || v == "standard"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_round_trips_through_its_text() {
        let mut c = Config {
            preset: Preset::Custom,
            widgets: vec![Clock, Fps, Graph],
            anchor: Anchor::BottomRight,
            offset: (-24, 40),
            scale: 150,
            layout: Orientation::Horizontal,
            theme: Theme::Contrast,
            accent: Accent::Rgb([1, 2, 3]),
            opacity: 35,
            radius: 4,
            accent_bar: false,
            header: false,
            colors: false,
            fps_target: 144,
            fps_warn: Some(90),
            refresh: 10,
        };
        let mut again = Config::default();
        for key in KEYS {
            let text = c.get(key).expect(key);
            assert!(again.set(&format!("hud_{key}"), &text), "{key} = {text}");
        }
        assert_eq!(again, c);
        // The spec carries the same.
        let mut from_spec = Config::default();
        from_spec.apply_spec(&c.spec());
        assert_eq!(from_spec, c);
        c.fps_warn = None;
        assert_eq!(c.get("fps_warn").as_deref(), Some("auto"));
        assert_eq!(Config::default().spec(), "");
    }

    #[test]
    fn values_are_read_leniently_and_bad_ones_change_nothing() {
        let mut c = Config::default();
        assert!(c.set("scale", " 125 % "));
        assert_eq!(c.scale, 125);
        assert!(c.set("scale", "900"));
        assert_eq!(c.scale, 200);
        assert!(c.set("hud_offset_x", "-12px"));
        assert_eq!(c.offset.0, -12);
        assert!(c.set("anchor", "Bottom Center"));
        assert_eq!(c.anchor, Anchor::Bottom);
        assert!(c.set("accent", "#F42A42"));
        assert_eq!(c.accent, Accent::Rgb(BRAND));
        assert_eq!(c.accent.key(), "red");
        let before = c.clone();
        assert!(!c.set("scale", "big"));
        assert!(!c.set("theme", "neon"));
        assert!(!c.set("widgets", "nothing,here"));
        assert!(!c.set("no_such_key", "1"));
        assert_eq!(c, before);
        assert!(c.set("widgets", "fps, ms, fps, nonsense, graph"));
        assert_eq!(c.widgets, vec![Fps, FrameTime, Graph]);
    }

    #[test]
    fn a_spec_takes_its_known_keys_and_passes_over_the_rest() {
        let mut c = Config::default();
        let taken = c
            .apply_spec("preset=benchmark; hud_anchor=top-right ;bogus=1;scale=;widgets=fps,clock");
        assert_eq!(taken, ["preset", "anchor", "widgets"]);
        assert_eq!(c.preset, Preset::Benchmark);
        assert_eq!(c.anchor, Anchor::TopRight);
        assert_eq!(c.scale, 100);
    }

    #[test]
    fn presets_hold_what_they_promise() {
        assert_eq!(Preset::Minimal.widgets(), [Fps]);
        assert_eq!(Preset::Compact.widgets(), [Fps, FrameTime, Low1]);
        assert_eq!(Preset::Compact.orientation(), Orientation::Horizontal);
        for w in [Fps, Low1, Low01, Graph, MinMaxAvg] {
            assert!(Preset::Benchmark.widgets().contains(&w), "{w:?}");
        }
        assert!(Preset::Standard.widgets().contains(&Graph));
        // Detailed is everything, once each.
        let mut detailed = Preset::Detailed.widgets().to_vec();
        assert_eq!(detailed.len(), Widget::ALL.len());
        detailed.sort_by_key(|w| w.key());
        detailed.dedup();
        assert_eq!(detailed.len(), Widget::ALL.len());
        // Every preset and widget reads back from its key.
        for p in Preset::ALL {
            assert_eq!(Preset::parse(p.key()), Some(p));
        }
        for w in Widget::ALL {
            assert_eq!(Widget::parse(w.key()), Some(w));
        }
        for t in Theme::ALL {
            assert_eq!(Theme::parse(t.key()), Some(t));
        }
        // The theme's name before the rename still reads.
        assert_eq!(Theme::parse("victoryx"), Some(Theme::Revive));
        assert_eq!(Theme::parse("VictoryX"), Some(Theme::Revive));
        for a in Anchor::ALL {
            assert_eq!(Anchor::parse(a.key()), Some(a));
            let (x, y) = a.cell();
            assert_eq!(Anchor::from_cell(x, y), a);
        }
        // Shift+F9 goes through them all and back.
        let mut p = Preset::Standard;
        for _ in 0..Preset::ALL.len() {
            p = p.next();
        }
        assert_eq!(p, Preset::Standard);
    }

    #[test]
    fn custom_uses_its_own_list_and_auto_the_presets_layout() {
        let mut c = Config::default();
        assert_eq!(c.widgets_now(), STANDARD);
        assert_eq!(c.orientation_now(), Orientation::Vertical);
        c.set("preset", "custom");
        c.set("widgets", "clock,fps");
        assert_eq!(c.widgets_now(), [Clock, Fps]);
        c.set("preset", "compact");
        assert_eq!(c.orientation_now(), Orientation::Horizontal);
        c.set("layout", "vertical");
        assert_eq!(c.orientation_now(), Orientation::Vertical);
    }

    #[test]
    fn the_r6_panel_options_carry_over() {
        let mut c = Config::default();
        assert!(c.legacy("panel_corner", "bottom-right"));
        assert!(c.legacy("panel_scale", "80"));
        assert!(c.legacy("panel_opacity", "25"));
        assert!(c.legacy("panel_color", "wine"));
        assert!(!c.legacy("panel_small_detail", "0"));
        assert_eq!(
            (c.anchor, c.scale, c.opacity, c.theme),
            (Anchor::BottomRight, 80, 25, Theme::Wine)
        );
        c.legacy("panel_color", "navy");
        assert_eq!(c.theme, Theme::Revive);
        // F9's start value.
        assert_eq!(start("", true), (false, None));
        assert_eq!(start("0", true), (false, None));
        assert_eq!(start(" MINI ", true), (true, Some(Preset::Compact)));
        assert_eq!(start("small", false), (true, Some(Preset::Minimal)));
        assert_eq!(start("1", true), (true, None));
        assert_eq!(start("medium", true), (true, None));
        assert_eq!(start("benchmark", true), (true, Some(Preset::Benchmark)));
    }

    #[test]
    fn rates_are_coloured_by_the_target() {
        let mut c = Config::default();
        let p = c.palette();
        assert_eq!(rate_colour(&c, &p, 60.0), p.value);
        assert_eq!(rate_colour(&c, &p, 54.0), p.value);
        assert_eq!(rate_colour(&c, &p, 45.0), p.warn);
        assert_eq!(rate_colour(&c, &p, 29.0), p.bad);
        c.fps_warn = Some(50);
        assert_eq!(rate_colour(&c, &p, 45.0), p.bad);
        c.colors = false;
        assert_eq!(rate_colour(&c, &p, 10.0), p.value);
        assert_eq!(
            Config {
                theme: Theme::Text,
                ..Config::default()
            }
            .ground_opacity(),
            0.0
        );
        assert_eq!(
            Config {
                theme: Theme::Contrast,
                opacity: 10,
                ..Config::default()
            }
            .ground_opacity(),
            0.95
        );
    }

    #[test]
    fn anchors_offsets_and_edges() {
        let out = (1920, 1080);
        let size = (200, 100);
        assert_eq!(place(Anchor::TopLeft, (0, 0), size, out, 16), (16, 16));
        assert_eq!(place(Anchor::Top, (0, 0), size, out, 16), (860, 16));
        assert_eq!(place(Anchor::TopRight, (0, 0), size, out, 16), (1704, 16));
        assert_eq!(place(Anchor::Left, (0, 0), size, out, 16), (16, 490));
        assert_eq!(place(Anchor::Center, (0, 0), size, out, 16), (860, 490));
        assert_eq!(place(Anchor::Right, (0, 0), size, out, 16), (1704, 490));
        assert_eq!(place(Anchor::BottomLeft, (0, 0), size, out, 16), (16, 964));
        assert_eq!(place(Anchor::Bottom, (0, 0), size, out, 16), (860, 964));
        assert_eq!(
            place(Anchor::BottomRight, (0, 0), size, out, 16),
            (1704, 964)
        );
        // Offsets move it right and down, and never off the output.
        assert_eq!(place(Anchor::TopLeft, (100, 50), size, out, 16), (116, 66));
        assert_eq!(
            place(Anchor::BottomRight, (-100, -50), size, out, 16),
            (1604, 914)
        );
        assert_eq!(place(Anchor::TopLeft, (-500, -500), size, out, 16), (0, 0));
        assert_eq!(
            place(Anchor::BottomRight, (500, 500), size, out, 16),
            (1720, 980)
        );
        // Too large: at the edge.
        assert_eq!(place(Anchor::Center, (0, 0), (2000, 1200), out, 16), (0, 0));
        assert_eq!(
            place(Anchor::BottomRight, (0, 0), (1910, 100), out, 16),
            (0, 964)
        );
    }

    #[test]
    fn theme_aliases_and_names() {
        for (text, want) in [
            ("red", Theme::Revive),
            ("black", Theme::Revive),
            ("default", Theme::Revive),
            ("victory", Theme::Revive),
            ("victoryx", Theme::Revive),
            (" ReViVe ", Theme::Revive),
            ("mono", Theme::Graphite),
            ("grey", Theme::Graphite),
            ("gray", Theme::Graphite),
            ("high-contrast", Theme::Contrast),
            ("high_contrast", Theme::Contrast),
            ("hc", Theme::Contrast),
            ("transparent", Theme::Text),
            ("text-only", Theme::Text),
            ("none", Theme::Text),
            ("wine", Theme::Wine),
            (" WINE ", Theme::Wine),
            ("brown", Theme::Brown),
        ] {
            assert_eq!(Theme::parse(text), Some(want), "{text:?}");
        }
        assert_eq!(Theme::parse("neon"), None);
        assert_eq!(Theme::parse(""), None);
        assert_eq!(Theme::ALL.len(), 6);
        assert_eq!(Theme::Revive.name(), "ReVIve red");
        assert_eq!(Theme::Graphite.name(), "Graphite mono");
        assert_eq!(Theme::Contrast.name(), "High contrast");
        assert_eq!(Theme::Wine.name(), "Wine");
        assert_eq!(Theme::Brown.name(), "Brown");
    }

    #[test]
    fn palettes_paint_each_theme() {
        let revive = Palette {
            ground: Some(([0x13, 0x19, 0x21], [0x0B, 0x0F, 0x14])),
            border: Some([0x2E, 0x36, 0x42]),
            least_opacity: 0,
            value: [0xF0, 0xF4, 0xFA],
            label: [0x7E, 0x8D, 0xA3],
            accent: BRAND,
            track: [0x24, 0x2C, 0x38],
            good: [0x4E, 0xD4, 0x98],
            warn: [0xF2, 0xB2, 0x4C],
            bad: BRAND,
        };
        assert_eq!(Theme::Revive.palette(), revive);
        assert_eq!(
            Theme::Graphite.palette(),
            Palette {
                ground: Some(([42, 42, 45], [36, 36, 39])),
                border: Some([72, 72, 78]),
                label: [170, 170, 176],
                accent: [232, 232, 236],
                track: [64, 64, 70],
                ..revive
            }
        );
        let contrast = Palette {
            ground: Some(([0x0B, 0x0F, 0x14], [0x0B, 0x0F, 0x14])),
            border: Some([0xF0, 0xF4, 0xFA]),
            least_opacity: 95,
            label: [0xD4, 0xDC, 0xE8],
            track: [0x4A, 0x55, 0x66],
            warn: [0xFF, 0xC8, 0x3D],
            ..revive
        };
        assert_eq!(Theme::Contrast.palette(), contrast);
        assert_eq!(
            Theme::Text.palette(),
            Palette {
                ground: None,
                border: None,
                label: [0xD4, 0xDC, 0xE8],
                track: [0xB6, 0xC2, 0xD4],
                ..revive
            }
        );
        assert_eq!(
            Theme::Wine.palette(),
            Palette {
                ground: Some(([58, 10, 22], [52, 9, 20])),
                border: Some([96, 30, 46]),
                label: [214, 176, 182],
                accent: [246, 246, 246],
                track: [92, 34, 48],
                ..revive
            }
        );
        assert_eq!(
            Theme::Brown.palette(),
            Palette {
                ground: Some(([48, 30, 17], [44, 27, 15])),
                border: Some([84, 58, 38]),
                label: [214, 190, 166],
                track: [84, 60, 42],
                ..revive
            }
        );
    }

    #[test]
    fn accent_names_hex_and_keys() {
        for t in ["auto", "theme", "default", " Theme "] {
            assert_eq!(Accent::parse(t), Some(Accent::Theme), "{t:?}");
            assert_eq!(Accent::Theme.key(), "auto");
        }
        for (name, rgb) in ACCENTS {
            assert_eq!(Accent::parse(name), Some(Accent::Rgb(rgb)), "{name}");
            assert_eq!(
                Accent::parse(&format!(" {} ", name.to_ascii_uppercase())),
                Some(Accent::Rgb(rgb)),
                "{name}"
            );
            let acc = Accent::Rgb(rgb);
            assert_eq!(acc.key(), name);
            assert_eq!(Accent::parse(&acc.key()), Some(acc), "{name}");
        }
        for (text, rgb) in [
            ("#F42A42", BRAND),
            ("f42a42", BRAND),
            (" #abcdef ", [0xAB, 0xCD, 0xEF]),
            ("000000", [0, 0, 0]),
            ("#01020f", [1, 2, 15]),
        ] {
            assert_eq!(Accent::parse(text), Some(Accent::Rgb(rgb)), "{text:?}");
        }
        for bad in [
            "", "#", "#fff", "fff", "#ffff", "#fffffff", "#gggggg", "f42a4", "0xF42A42", "reddish",
        ] {
            assert_eq!(Accent::parse(bad), None, "{bad:?}");
        }
        let custom = Accent::Rgb([0xAB, 0xCD, 0xEF]);
        assert_eq!(custom.key(), "#abcdef");
        assert_eq!(Accent::Rgb([1, 2, 3]).key(), "#010203");
        assert_eq!(Accent::parse(&custom.key()), Some(custom));
    }

    #[test]
    fn switches_and_numbers_are_read_leniently() {
        let mut c = Config::default();
        for (text, want) in [
            ("1", true),
            ("on", true),
            (" TRUE ", true),
            ("yes", true),
            ("0", false),
            ("off", false),
            ("False", false),
            (" no ", false),
        ] {
            assert!(c.set("header", text), "{text:?}");
            assert_eq!(c.header, want, "{text:?}");
            assert_eq!(
                c.get("header").as_deref(),
                Some(if want { "1" } else { "0" })
            );
            assert!(c.set("accent_bar", text));
            assert_eq!(c.accent_bar, want);
            assert!(c.set("colours", text));
            assert_eq!(c.colors, want);
            assert_eq!(
                c.get("colors").as_deref(),
                Some(if want { "1" } else { "0" })
            );
        }
        let before = c.clone();
        for text in ["2", "maybe", "", "onoff"] {
            assert!(!c.set("header", text), "{text:?}");
        }
        assert_eq!(c, before);
        for (key, text, want) in [
            ("scale", "125.6", 126u16),
            ("scale", "1e3", 200),
            ("scale", "49", 50),
            ("scale", "50", 50),
            ("radius", "24.4", 24),
            ("radius", "25", 24),
            ("radius", "-3", 0),
            ("opacity", "100", 100),
            ("opacity", "101", 100),
            ("opacity", "-1", 0),
            ("fps_target", "10", 10),
            ("fps_target", "9", 10),
            ("fps_target", "1001", 1000),
            ("fps_target", "120hz", 120),
            ("refresh", "1", 1),
            ("refresh", "0", 1),
            ("refresh", "11", 10),
            ("refresh", "5.6", 6),
        ] {
            assert!(c.set(key, text), "{key}={text}");
            assert_eq!(
                c.get(key).and_then(|v| v.parse::<u16>().ok()),
                Some(want),
                "{key}={text}"
            );
        }
        assert!(c.set("offset_x", "-4001"));
        assert_eq!(c.offset.0, -4000);
        assert!(c.set("offset_x", "9999"));
        assert_eq!(c.offset.0, 4000);
        assert!(c.set("offset_x", "12.5px"));
        assert_eq!(c.offset.0, 13);
        assert!(c.set("offset_y", "-12.4px"));
        assert_eq!(c.offset.1, -12);
        assert!(c.set("fps_warn", "auto"));
        assert_eq!(c.fps_warn, None);
        assert!(c.set("fps_warn", ""));
        assert_eq!(c.fps_warn, None);
        assert!(c.set("fps_warn", " DEFAULT "));
        assert_eq!(c.fps_warn, None);
        assert!(c.set("fps_warn", "300"));
        assert_eq!(c.fps_warn, Some(300));
        assert!(c.set("fps_warn", "4"));
        assert_eq!(c.fps_warn, Some(5));
        assert!(c.set("fps_warn", "2000"));
        assert_eq!(c.fps_warn, Some(1000));
        assert!(!c.set("fps_warn", "x"));
        assert_eq!(c.fps_warn, Some(1000));
        let before = c.clone();
        for text in ["nan", "inf", "  ", "12abc", "1e999"] {
            assert!(!c.set("scale", text), "{text:?}");
        }
        for text in ["nan", "inf", "12abc", "1e999"] {
            assert!(!c.set("fps_warn", text), "{text:?}");
        }
        assert_eq!(c, before);
        assert!(c.set(" hud_scale ", "110"));
        assert_eq!(c.get("hud_scale").as_deref(), Some("110"));
        assert_eq!(c.get("scale").as_deref(), Some("110"));
        assert_eq!(bare("hud_scale"), "scale");
        assert_eq!(bare("scale"), "scale");
        assert_eq!(bare("hud_hud_x"), "hud_x");
        assert!(!c.set("nope", "1"));
        assert_eq!(c.get("nope"), None);
        assert_eq!(c.get("SCALE"), None);
        assert!(c.set("position", "bottom"));
        assert_eq!(c.anchor, Anchor::Bottom);
        assert_eq!(c.get("anchor").as_deref(), Some("bottom"));
        assert!(c.set("hud_layout", "row"));
        assert!(c.set("hud_theme", "wine"));
        assert!(c.set("hud_accent", "amber"));
        assert_eq!(
            (c.layout, c.theme, c.accent),
            (
                Orientation::Horizontal,
                Theme::Wine,
                Accent::Rgb([245, 176, 40])
            )
        );
    }

    #[test]
    fn warn_rate_clamps_and_rate_colour_edges() {
        let mut c = Config::default();
        assert_eq!((c.fps_target, c.fps_warn, c.warn_fps()), (60, None, 30));
        c.fps_warn = Some(20);
        assert_eq!(c.warn_fps(), 20);
        c.fps_warn = Some(100);
        assert_eq!(
            c.warn_fps(),
            60,
            "a warning rate above the target is taken at the target"
        );
        c.fps_target = 50;
        assert_eq!(c.warn_fps(), 50);
        c.fps_target = 11;
        c.fps_warn = None;
        assert_eq!(c.warn_fps(), 5);
        c.fps_target = 1;
        assert_eq!(c.warn_fps(), 0);
        c.fps_target = 0;
        c.fps_warn = Some(5);
        assert_eq!(c.warn_fps(), 0);

        let c = Config::default();
        let p = c.palette();
        assert_eq!(rate_colour(&c, &p, f32::NAN), p.value);
        assert_eq!(rate_colour(&c, &p, f32::INFINITY), p.value);
        assert_eq!(rate_colour(&c, &p, f32::NEG_INFINITY), p.value);
        // Default target 60, warning 30: bad under 29.5 (fps + 0.5 < 30), otherwise warn under 53.5.
        assert_eq!(rate_colour(&c, &p, 29.4), p.bad);
        assert_eq!(rate_colour(&c, &p, 29.5), p.warn);
        assert_eq!(rate_colour(&c, &p, 53.4), p.warn);
        assert_eq!(rate_colour(&c, &p, 53.5), p.value);
        // A warning rate above the target is the target: bad just under it.
        let c = Config {
            fps_warn: Some(90),
            ..Config::default()
        };
        let p = c.palette();
        assert_eq!(rate_colour(&c, &p, 59.4), p.bad);
        assert_eq!(rate_colour(&c, &p, 59.5), p.value);
        // Target 100: the near-warning band starts a tenth under it.
        let c = Config {
            fps_target: 100,
            ..Config::default()
        };
        let p = c.palette();
        assert_eq!(rate_colour(&c, &p, 49.4), p.bad);
        assert_eq!(rate_colour(&c, &p, 49.5), p.warn);
        assert_eq!(rate_colour(&c, &p, 89.4), p.warn);
        assert_eq!(rate_colour(&c, &p, 89.5), p.value);
        let off = Config {
            colors: false,
            ..Config::default()
        };
        assert_eq!(rate_colour(&off, &p, 1.0), p.value);
    }

    #[test]
    fn spec_lists_changed_keys_in_order_and_parses_newlines() {
        let mut c = Config::default();
        assert_eq!(c.spec(), "");
        assert!(c.set("anchor", "bottom"));
        assert!(c.set("widgets", "clock,fps"));
        assert!(c.set("scale", "125"));
        assert!(c.set("theme", "wine"));
        assert!(c.set("opacity", "100"));
        assert!(c.set("header", "0"));
        assert!(c.set("fps_target", "144"));
        assert_eq!(
            c.spec(),
            "widgets=clock,fps;anchor=bottom;scale=125;theme=wine;opacity=100;header=0;fps_target=144"
        );
        let mut again = Config::default();
        assert_eq!(
            again.apply_spec(&c.spec()),
            [
                "widgets",
                "anchor",
                "scale",
                "theme",
                "opacity",
                "header",
                "fps_target"
            ]
        );
        assert_eq!(again, c);
        let mut d = Config::default();
        let taken = d.apply_spec("preset=custom\n hud_layout = horizontal ;\n\nscale=150");
        assert_eq!(taken, ["preset", "layout", "scale"]);
        assert_eq!(
            (d.preset, d.layout, d.scale),
            (Preset::Custom, Orientation::Horizontal, 150)
        );
        // Parts without a value, unknown keys and bad values are passed over; a later key wins.
        let mut e = Config::default();
        let taken = e.apply_spec("scale;nope=1;scale=150;theme=neon;scale=90;widgets=fps=x");
        assert_eq!(taken, ["scale", "scale"]);
        assert_eq!(e.scale, 90);
        assert_eq!(e.widgets, STANDARD.to_vec());
        assert_eq!(Config::default().apply_spec(""), Vec::<String>::new());
        // `hud_` before the key is allowed and stripped from the names taken.
        let mut f = Config::default();
        assert_eq!(
            f.apply_spec("hud_radius=4;hud_refresh=8"),
            ["radius", "refresh"]
        );
    }

    #[test]
    fn legacy_keys_widgets_empty_custom_and_ground_opacity() {
        assert_eq!(legacy_key("anchor"), Some("panel_corner"));
        assert_eq!(legacy_key("hud_anchor"), Some("panel_corner"));
        assert_eq!(legacy_key("hud_scale"), Some("panel_scale"));
        assert_eq!(legacy_key(" hud_scale "), None, "not trimmed");
        assert_eq!(legacy_key("opacity"), Some("panel_opacity"));
        assert_eq!(legacy_key("hud_theme"), Some("panel_color"));
        for k in ["preset", "widgets", "header", "panel_corner", ""] {
            assert_eq!(legacy_key(k), None, "{k:?}");
        }
        let mut c = Config::default();
        for (text, want) in [
            ("top-right", Anchor::TopRight),
            ("right", Anchor::TopRight),
            ("bottom-left", Anchor::BottomLeft),
            ("bottom-right", Anchor::BottomRight),
            ("top-left", Anchor::TopLeft),
            ("center", Anchor::TopLeft),
            ("", Anchor::TopLeft),
        ] {
            assert!(c.legacy("panel_corner", text));
            assert_eq!(c.anchor, want, "{text:?}");
        }
        for (text, want) in [
            ("graphite", Theme::Graphite),
            ("wine", Theme::Wine),
            (" brown ", Theme::Brown),
            ("revive", Theme::Revive),
            ("junk", Theme::Revive),
        ] {
            assert!(c.legacy("panel_color", text));
            assert_eq!(c.theme, want, "{text:?}");
        }
        assert!(c.legacy("panel_scale", "80"));
        assert_eq!(c.scale, 80);
        assert!(!c.legacy("panel_scale", "big"));
        assert_eq!(c.scale, 80);
        assert!(c.legacy("panel_opacity", "150"));
        assert_eq!(c.opacity, 100);
        let before = c.clone();
        assert!(!c.legacy("panel_unknown", "1"));
        assert_eq!(c, before);

        // A custom preset with no widgets falls back to the standard list.
        let empty = Config {
            preset: Preset::Custom,
            widgets: vec![],
            ..Config::default()
        };
        assert_eq!(empty.widgets_now(), STANDARD);
        let own = Config {
            preset: Preset::Custom,
            widgets: vec![Clock],
            ..Config::default()
        };
        assert_eq!(own.widgets_now(), &[Clock]);
        let standard = Config {
            preset: Preset::Standard,
            widgets: vec![Clock],
            ..Config::default()
        };
        assert_eq!(standard.widgets_now(), STANDARD);
        let mut set = Config::default();
        assert!(!set.set("widgets", ",|+ "));
        assert_eq!(set.widgets, STANDARD.to_vec());

        // The accent overrides the theme's own, and leaves the rest of the palette alone.
        let wine = Theme::Wine.palette();
        let c = Config {
            theme: Theme::Wine,
            accent: Accent::Rgb([1, 2, 3]),
            ..Config::default()
        };
        assert_eq!(c.palette().accent, [1, 2, 3]);
        assert_eq!(c.palette().ground, wine.ground);
        let c = Config {
            theme: Theme::Wine,
            accent: Accent::Theme,
            ..Config::default()
        };
        assert_eq!(c.palette(), wine);

        // The ground's opacity: none for text only, at least the theme's floor, at most 1.
        let at = |theme, opacity| {
            Config {
                theme,
                opacity,
                ..Config::default()
            }
            .ground_opacity()
        };
        assert_eq!(at(Theme::Text, 100), 0.0);
        assert_eq!(at(Theme::Contrast, 10), 0.95);
        assert_eq!(at(Theme::Contrast, 100), 1.0);
        assert_eq!(at(Theme::Revive, 85), 0.85);
        assert_eq!(at(Theme::Revive, 0), 0.0);
        assert_eq!(at(Theme::Revive, 100), 1.0);
        assert_eq!(at(Theme::Brown, 50), 0.5);
        assert_eq!(
            Config {
                theme: Theme::Revive,
                opacity: 200,
                ..Config::default()
            }
            .ground_opacity(),
            1.0
        );
    }

    #[test]
    fn start_values_map_to_shown_and_preset() {
        for v in ["", "0", "off", "FALSE", " no ", " Off "] {
            assert_eq!(start(v, true), (false, None), "{v:?}");
            assert_eq!(start(v, false), (false, None), "{v:?}");
        }
        assert_eq!(start("mini", true), (true, Some(Preset::Compact)));
        assert_eq!(start("mini", false), (true, Some(Preset::Minimal)));
        assert_eq!(start("small", true), (true, Some(Preset::Compact)));
        assert_eq!(start("small", false), (true, Some(Preset::Minimal)));
        assert_eq!(start(" MINI ", false), (true, Some(Preset::Minimal)));
        assert_eq!(start("standard", false), (true, Some(Preset::Standard)));
        // `default` also parses as standard, but only the literal word asks for that preset.
        assert_eq!(start("default", true), (true, None));
        assert_eq!(start("full", true), (true, Some(Preset::Detailed)));
        assert_eq!(start("all", false), (true, Some(Preset::Detailed)));
        assert_eq!(start("everying", true), (true, None));
        assert_eq!(start("bench", true), (true, Some(Preset::Benchmark)));
        assert_eq!(start("benchmark", false), (true, Some(Preset::Benchmark)));
        assert_eq!(start("minimal", false), (true, Some(Preset::Minimal)));
        assert_eq!(start("compact", false), (true, Some(Preset::Compact)));
        assert_eq!(start("own", true), (true, Some(Preset::Custom)));
        assert_eq!(start("custom", true), (true, Some(Preset::Custom)));
        assert_eq!(start("detailed", true), (true, Some(Preset::Detailed)));
        assert_eq!(start("weird", true), (true, None));
    }

    #[test]
    fn widgets_text_parse_and_aliases() {
        assert_eq!(widgets_text(&[]), "");
        assert_eq!(widgets_text(&[Clock, Fps]), "clock,fps");
        assert_eq!(
            parse_widgets("fps+graph|clock graph"),
            Some(vec![Fps, Graph, Clock])
        );
        assert_eq!(parse_widgets("clock,fps,clock"), Some(vec![Clock, Fps]));
        assert_eq!(
            parse_widgets(" FPS , FrameTime , 1% "),
            Some(vec![Fps, FrameTime, Low1])
        );
        assert_eq!(
            parse_widgets(&widgets_text(&Widget::ALL)),
            Some(Widget::ALL.to_vec())
        );
        assert_eq!(parse_widgets("fps,nope"), Some(vec![Fps]));
        for bad in ["", ", , | +", "nope", "fps=graph"] {
            assert_eq!(parse_widgets(bad), None, "{bad:?}");
        }
        for (text, want) in [
            ("ms", FrameTime),
            ("frame_time", FrameTime),
            ("framerate", Fps),
            ("frame_rate", Fps),
            ("1%", Low1),
            ("1%low", Low1),
            ("low", Low1),
            ("0.1%", Low01),
            ("0.1%low", Low01),
            ("minmax", MinMaxAvg),
            ("min_max_avg", MinMaxAvg),
            ("frametimes", Graph),
            ("pools", VramPools),
            ("commit", Ram),
            ("memory", Ram),
            ("framegen", FrameGen),
            ("frame_generation", FrameGen),
            ("res", Resolution),
            ("shaders", Pipelines),
            ("compiles", Pipelines),
            ("copy", Copied),
            ("stutter", Hitches),
            ("consistency", Pacing),
            ("time", Clock),
        ] {
            assert_eq!(Widget::parse(text), Some(want), "{text:?}");
        }
        assert_eq!(Widget::parse(""), None);
        assert_eq!(Widget::parse("fps2"), None);
    }
}
