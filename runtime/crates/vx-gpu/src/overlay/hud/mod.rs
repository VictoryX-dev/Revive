//! The performance HUD (F9): the metrics chosen ([`config`]) painted on the processor a few times
//! a second into a translucent picture the overlay blends over the output, held at one of nine
//! places with an offset ([`config::place`]).
//!
//! F9 shows and hides it (`super::perf::key`); Shift+F9 goes to the next preset. Its options come
//! at the start from `REVIVE_HUD` (`revive-runtime run` sets it from the menu's file's `hud_*` keys),
//! after r6's `REVIVE_PANEL_*` variables, and change live from the F10 menu ([`set`]).
//!
//! Hidden, it costs a present one atomic load (`super::perf::frame`). Shown, each of the title's
//! frames at the host's present notes its time into a ring allocated when the HUD showed
//! ([`frame`]: a lock and a store); a thread of its own wakes at the refresh rate, copies the
//! ring, reads the other counts (atomics, the system's memory and processor queries; no lock of
//! the submission path), paints the picture and hands it to the overlay. It ends when the HUD
//! hides, and its fonts and pictures with it.

pub mod config;
mod paint;
mod shapes;
mod snapshot;

use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use config::{Anchor, Config, Preset};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The options now, made from the environment the first time ([`from_env`]).
static CONFIG: Mutex<Option<Config>> = Mutex::new(None);
/// Whether the HUD shows: [`UNREAD`] until the environment was read.
static SHOWN: AtomicU8 = AtomicU8::new(UNREAD);
const UNREAD: u8 = 2;
/// One more at each show and hide: a painting thread of an older one ends.
static SESSION: AtomicU32 = AtomicU32::new(0);
/// The anchor's index and the offset, for [`place`] on the present path.
static ANCHOR: AtomicU8 = AtomicU8::new(0);
static OFFSET: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
/// The output size the last picture was asked for (`width << 32 | height`, 0 before).
static OUTPUT: AtomicU64 = AtomicU64::new(0);
/// Held while the HUD shows or hides and while a picture is handed to the overlay: a picture
/// painted as the HUD hides is not shown after.
static SHOWING: Mutex<()> = Mutex::new(());
/// Wakes the painting thread early (an option changed, the HUD hid).
static WAKE: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

/// The options as the start gives them: the defaults, r6's panel variables, `REVIVE_HUD`, and
/// whether `REVIVE_PERF_OVERLAY` shows the HUD (and with which preset).
fn from_env() -> (Config, bool) {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let mut c = Config::default();
    for key in [
        "panel_corner",
        "panel_scale",
        "panel_opacity",
        "panel_color",
    ] {
        if let Some(v) = var(&format!("REVIVE_{}", key.to_ascii_uppercase())) {
            c.legacy(key, &v);
        }
    }
    let taken = var("REVIVE_HUD")
        .map(|spec| c.apply_spec(&spec))
        .unwrap_or_default();
    let small_detail = var("REVIVE_PANEL_SMALL_DETAIL")
        .is_none_or(|v| !matches!(v.trim(), "0" | "off" | "false"));
    let (shown, preset) = config::start(
        &var("REVIVE_PERF_OVERLAY").unwrap_or_default(),
        small_detail,
    );
    if let Some(p) = preset
        && !taken.iter().any(|k| k == "preset")
    {
        c.preset = p;
    }
    (c, shown)
}

/// The options, read from the environment the first time.
fn options() -> MutexGuard<'static, Option<Config>> {
    let mut held = lock(&CONFIG);
    if held.is_none() {
        let (c, shown) = from_env();
        publish_place(&c);
        *held = Some(c);
        let _ =
            SHOWN.compare_exchange(UNREAD, u8::from(shown), Ordering::AcqRel, Ordering::Acquire);
    }
    held
}

fn publish_place(c: &Config) {
    let at = Anchor::ALL.iter().position(|&a| a == c.anchor).unwrap_or(0);
    ANCHOR.store(at as u8, Ordering::Relaxed);
    OFFSET[0].store(c.offset.0, Ordering::Relaxed);
    OFFSET[1].store(c.offset.1, Ordering::Relaxed);
}

/// The options now.
pub fn config() -> Config {
    options().clone().unwrap_or_default()
}

/// Whether the HUD shows.
pub fn shown() -> bool {
    match SHOWN.load(Ordering::Acquire) {
        UNREAD => {
            drop(options());
            SHOWN.load(Ordering::Acquire) == 1
        }
        s => s == 1,
    }
}

fn wake() {
    let (count, cv) = &WAKE;
    *lock(count) += 1;
    cv.notify_all();
}

/// Sets an option by its key in the menu's file (`hud_preset`, or without `hud_`), at once. False
/// for a key that is not one or a value it does not take.
pub fn set(key: &str, value: &str) -> bool {
    let done = {
        let mut held = options();
        let c = held.as_mut().expect("read above");
        let done = c.set(key, value);
        publish_place(c);
        done
    };
    if done {
        wake();
    }
    done
}

/// One of r6's panel options (`panel_corner`, `panel_scale`, `panel_opacity`, `panel_color`) as
/// what it became, at once.
pub fn set_legacy(key: &str, value: &str) -> bool {
    let done = {
        let mut held = options();
        let c = held.as_mut().expect("read above");
        let done = c.legacy(key, value);
        publish_place(c);
        done
    };
    if done {
        wake();
    }
    done
}

/// An option's value as its text is kept (none for a key that is not one).
pub fn get(key: &str) -> Option<String> {
    options().as_ref().and_then(|c| c.get(key))
}

/// Shows or hides the HUD from the next present on.
pub fn set_shown(on: bool) {
    let _showing = lock(&SHOWING);
    let _ = shown();
    if (SHOWN.load(Ordering::Acquire) == 1) == on {
        return;
    }
    SHOWN.store(u8::from(on), Ordering::Release);
    SESSION.fetch_add(1, Ordering::AcqRel);
    *lock(&RECORDER) = None;
    if !on {
        super::hide_corner();
    }
    wake();
}

/// F9: shown, hidden.
pub fn toggle() {
    set_shown(!shown());
}

/// Shift+F9: the next preset, shown (for this run; F10 or the launcher keep one).
pub fn next_preset() -> Preset {
    let next = {
        let mut held = options();
        let c = held.as_mut().expect("read above");
        c.preset = c.preset.next();
        c.preset
    };
    tracing::info!(preset = next.key(), "performance HUD: preset");
    if shown() {
        wake();
    } else {
        set_shown(true);
    }
    next
}

/// Where the HUD's picture `size` goes on an output `output`, `margin` in from its edges.
pub(crate) fn place(size: (u32, u32), output: (u32, u32), margin: u32) -> (u32, u32) {
    let anchor = Anchor::ALL[usize::from(ANCHOR.load(Ordering::Relaxed)).min(8)];
    let offset = (
        OFFSET[0].load(Ordering::Relaxed),
        OFFSET[1].load(Ordering::Relaxed),
    );
    config::place(anchor, offset, size, output, margin)
}

/// The most frame times kept: a minute at 1000 frames a second.
const RING: usize = 1 << 16;
/// What the lows and the lowest, mean and highest rate are of.
const WINDOW_MS: f32 = 60_000.0;

/// The title's frames while the HUD shows: their times (ms) in a ring, the last [`WINDOW_MS`]
/// of them counted.
struct Recorder {
    session: u32,
    last: Option<Instant>,
    times: Box<[f32]>,
    /// Where the next time goes, and how many of the newest are in the window and their sum.
    head: usize,
    len: usize,
    sum: f32,
}

static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);

impl Recorder {
    fn new(session: u32) -> Recorder {
        Recorder {
            session,
            last: None,
            times: vec![0.0; RING].into_boxed_slice(),
            head: 0,
            len: 0,
            sum: 0.0,
        }
    }

    fn push(&mut self, ms: f32) {
        self.times[self.head] = ms;
        self.head = (self.head + 1) % RING;
        self.sum += ms;
        if self.len < RING {
            self.len += 1;
        } else {
            self.sum -= self.oldest();
        }
        // (The oldest falls out once the rest make the window.)
        while self.len > 1 && self.sum - self.oldest() >= WINDOW_MS {
            self.sum -= self.oldest();
            self.len -= 1;
        }
    }

    fn oldest(&self) -> f32 {
        self.times[(self.head + RING - self.len) % RING]
    }

    /// The window's times, oldest first, into `to`.
    fn copy_into(&self, to: &mut Vec<f32>) {
        to.clear();
        let start = (self.head + RING - self.len) % RING;
        if start + self.len <= RING {
            to.extend_from_slice(&self.times[start..start + self.len]);
        } else {
            to.extend_from_slice(&self.times[start..]);
            to.extend_from_slice(&self.times[..self.head]);
        }
    }
}

/// One of the title's frames reached the host's present while the HUD shows: its time noted.
pub(crate) fn frame() {
    let now = Instant::now();
    let mut held = lock(&RECORDER);
    match held.as_mut() {
        Some(r) => {
            if let Some(last) = r.last.replace(now) {
                r.push(now.duration_since(last).as_secs_f32() * 1000.0);
            }
        }
        None => {
            drop(held);
            start();
        }
    }
}

/// The HUD shows with no record: one made (with the ring, once a show) and a painting thread
/// started for it.
fn start() {
    let _showing = lock(&SHOWING);
    if !shown() || lock(&RECORDER).is_some() {
        return;
    }
    let session = SESSION.load(Ordering::Acquire);
    *lock(&RECORDER) = Some(Recorder::new(session));
    let spawned = std::thread::Builder::new()
        .name("vx-perf-hud".into())
        .spawn(move || paint_loop(session));
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "performance HUD: no painting thread");
    }
}

fn output() -> (u32, u32) {
    match OUTPUT.load(Ordering::Relaxed) {
        0 => (1920, 1080),
        v => ((v >> 32) as u32, v as u32),
    }
}

/// The frames the graph has: at most one each two of the reference's pixels across.
const GRAPH: usize = 150;

/// The painting thread of `session`: paints, hands the picture over, waits for the refresh (or
/// a change), until the HUD hides.
fn paint_loop(session: u32) {
    let mut times = Vec::with_capacity(RING);
    let mut taker = snapshot::Taker::default();
    let alive = || SESSION.load(Ordering::Acquire) == session && SHOWN.load(Ordering::Acquire) == 1;
    while alive() {
        let c = config();
        {
            let held = lock(&RECORDER);
            match held.as_ref() {
                Some(r) if r.session == session => r.copy_into(&mut times),
                _ => return,
            }
        }
        let out = output();
        let s = taker.take(&times, c.widgets_now(), GRAPH, out);
        if let Some(picture) = paint::paint(&s, &c, out) {
            let _showing = lock(&SHOWING);
            if !alive() {
                return;
            }
            super::show_painted_in_corner(painter(Arc::new(picture), out));
        }
        let (count, cv) = &WAKE;
        let seen = *lock(count);
        let every = Duration::from_millis(1000 / u64::from(c.refresh.clamp(1, 10)));
        let _ = cv.wait_timeout_while(lock(count), every, |n| *n == seen);
    }
}

/// The overlay's painter of `picture`, painted for an output `painted_for`: given only for that
/// output (another's size is noted for the next picture).
fn painter(picture: Arc<(u32, u32, Vec<[u8; 4]>)>, painted_for: (u32, u32)) -> super::Painter {
    Arc::new(move |w, h| {
        OUTPUT.store(u64::from(w) << 32 | u64::from(h), Ordering::Relaxed);
        ((w, h) == painted_for).then(|| (picture.0, picture.1, picture.2.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::config::{Theme, Widget};
    use super::snapshot::{self, Rates, Snapshot};
    use super::*;

    #[test]
    fn the_ring_keeps_a_minute_of_frames_in_order() {
        let mut r = Recorder::new(0);
        for i in 0..10 {
            r.push(i as f32 + 1.0);
        }
        let mut out = Vec::new();
        r.copy_into(&mut out);
        assert_eq!(out, (1..=10).map(|i| i as f32).collect::<Vec<_>>());
        // 10 ms frames for two minutes: the window holds the last minute's.
        let mut r = Recorder::new(0);
        for _ in 0..12_000 {
            r.push(10.0);
        }
        r.copy_into(&mut out);
        assert_eq!(out.len(), 6000);
        assert!((r.sum - 60_000.0).abs() < 1.0);
        // More frames than the ring holds: it wraps and stays in order.
        let mut r = Recorder::new(0);
        for i in 0..RING + 5 {
            r.push(0.5 + (i % 3) as f32 * 1e-3);
        }
        r.copy_into(&mut out);
        assert_eq!(out.len(), RING);
        assert_eq!(out[RING - 1], 0.5 + ((RING + 4) % 3) as f32 * 1e-3);
    }

    /// A snapshot as a game at about 60 fps with a hitch, frame generation on and DLSS.
    fn sample() -> Snapshot {
        let graph: Vec<f32> = (0..GRAPH)
            .map(|i| 15.5 + ((i * 37) % 11) as f32 * 0.3 + if i == 140 { 22.0 } else { 0.0 })
            .collect();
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
            graph,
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
            .map(|(rank, (name, bytes, delta))| snapshot::Pool {
                name: name.into(),
                bytes,
                colour: snapshot::pool_colour(rank),
                delta,
            })
            .collect(),
            commit_delta: Some(40 << 20),
            commit: Some(9_800 << 20),
            ram: Some((21_300 << 20, 32_000 << 20)),
            upscaler: Some(("DLSS", 2.0 / 3.0)),
            generation: (2, "DLSS"),
            render: Some(((1712, 960), (2560, 1440))),
            output: (2560, 1440),
            pipelines: Some((89_215, 2, 5)),
            copied_mb: Some(0.3),
            clock: Some((21, 47)),
            session: Some(std::time::Duration::from_secs(3_723)),
        }
    }

    #[test]
    fn every_preset_and_theme_paints_inside_its_output() {
        for preset in Preset::ALL {
            for theme in Theme::ALL {
                for scale in [50, 100, 200] {
                    let c = Config {
                        preset,
                        theme,
                        scale,
                        ..Config::default()
                    };
                    let (w, h, px) = paint::paint(&sample(), &c, (1920, 1080)).expect("painted");
                    assert_eq!(px.len(), (w * h) as usize);
                    assert!(
                        w <= 1920 && h <= 1080,
                        "{preset:?} {theme:?} {scale}: {w}x{h}"
                    );
                    // Something is drawn solid.
                    assert!(px.iter().any(|p| p[3] > 200), "{preset:?} {theme:?}");
                }
            }
        }
    }

    #[test]
    fn a_session_reads_as_hours_minutes_and_seconds() {
        let text = |s| paint::session_text(std::time::Duration::from_secs(s));
        assert_eq!(text(59), "0:00:59");
        assert_eq!(text(3_723), "1:02:03");
        assert_eq!(text(100 * 3600), "100:00:00");
    }

    #[test]
    fn a_bar_is_wider_than_high_and_a_panel_grows_with_its_widgets() {
        let bar = Config {
            preset: Preset::Compact,
            ..Config::default()
        };
        let (w, h, _) = paint::paint(&sample(), &bar, (1920, 1080)).unwrap();
        assert!(w > 3 * h, "{w}x{h}");
        let few = Config {
            preset: Preset::Custom,
            widgets: vec![Widget::Fps, Widget::Clock],
            ..Config::default()
        };
        let all = Config {
            preset: Preset::Detailed,
            ..Config::default()
        };
        let (_, h_few, _) = paint::paint(&sample(), &few, (1920, 1080)).unwrap();
        let (_, h_all, _) = paint::paint(&sample(), &all, (1920, 1080)).unwrap();
        assert!(h_all > 3 * h_few);
        // Twice the scale (or twice the lines), about twice the size.
        let big = Config {
            scale: 200,
            ..few.clone()
        };
        let (w1, h1, _) = paint::paint(&sample(), &few, (1920, 1080)).unwrap();
        let (w2, h2, _) = paint::paint(&sample(), &big, (1920, 1080)).unwrap();
        let (w4, h4, _) = paint::paint(&sample(), &few, (3840, 2160)).unwrap();
        for (a, b) in [(w1, w2), (h1, h2), (w1, w4), (h1, h4)] {
            let r = b as f32 / a as f32;
            assert!((1.8..2.2).contains(&r), "{a} -> {b}");
        }
    }

    #[test]
    fn a_hud_too_large_for_the_output_is_made_smaller() {
        // Everything in one bar at twice the size on a small window.
        let c = Config {
            preset: Preset::Detailed,
            layout: config::Orientation::Horizontal,
            scale: 200,
            ..Config::default()
        };
        let (w, h, _) = paint::paint(&sample(), &c, (1280, 720)).unwrap();
        assert!(w <= 1280 && h <= 720, "{w}x{h}");
        let tall = Config {
            preset: Preset::Detailed,
            scale: 200,
            ..Config::default()
        };
        let (w, h, _) = paint::paint(&sample(), &tall, (1280, 720)).unwrap();
        assert!(w <= 1280 && h <= 720, "{w}x{h}");
    }

    #[test]
    fn missing_figures_paint_as_dashes_not_panics() {
        let c = Config {
            preset: Preset::Detailed,
            ..Config::default()
        };
        let empty = Snapshot {
            output: (1280, 720),
            ..Snapshot::default()
        };
        assert!(paint::paint(&empty, &c, (1280, 720)).is_some());
        let bar = Config {
            preset: Preset::Detailed,
            layout: config::Orientation::Horizontal,
            ..Config::default()
        };
        assert!(paint::paint(&empty, &bar, (1280, 720)).is_some());
    }

    /// PNG pictures of the HUD over a made-up game frame, each preset and theme, written where
    /// `REVIVE_HUD_PREVIEWS` says (nothing is written without it).
    #[test]
    fn previews() {
        let Some(dir) = std::env::var_os("REVIVE_HUD_PREVIEWS") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("the folder");
        let (w, h) = (1920u32, 1080u32);
        let mut shots: Vec<(String, Config)> = Vec::new();
        for preset in Preset::ALL {
            for scale in [100, 150] {
                shots.push((
                    format!("preset-{}-{scale}", preset.key()),
                    Config {
                        preset,
                        scale,
                        ..Config::default()
                    },
                ));
            }
        }
        for theme in Theme::ALL {
            shots.push((
                format!("theme-{}", theme.key()),
                Config {
                    theme,
                    ..Config::default()
                },
            ));
        }
        let anchors = [
            (Anchor::TopRight, "top-right"),
            (Anchor::Bottom, "bottom"),
            (Anchor::Center, "center"),
        ];
        for (anchor, name) in anchors {
            shots.push((
                format!("anchor-{name}-compact-150"),
                Config {
                    anchor,
                    preset: Preset::Compact,
                    scale: 150,
                    offset: (0, -40),
                    ..Config::default()
                },
            ));
        }
        shots.push((
            "benchmark-horizontal".into(),
            Config {
                preset: Preset::Benchmark,
                layout: config::Orientation::Horizontal,
                anchor: Anchor::Bottom,
                ..Config::default()
            },
        ));
        for scale in [100, 150] {
            shots.push((format!("warnings-standard-{scale}"), Config { scale, ..Config::default() }));
        }
        shots.push((
            "custom-amber-noheader".into(),
            Config {
                preset: Preset::Custom,
                widgets: vec![
                    Widget::Fps,
                    Widget::Graph,
                    Widget::Gpu,
                    Widget::Vram,
                    Widget::Clock,
                ],
                accent: config::Accent::Rgb([245, 176, 40]),
                header: false,
                anchor: Anchor::Right,
                ..Config::default()
            },
        ));
        let mut s = sample();
        s.output = (w, h);
        let backdrops = [("bright", backdrop(true, w, h)), ("dark", backdrop(false, w, h))];
        for ((name, c), (bg, base)) in shots
            .into_iter()
            .flat_map(|shot| backdrops.iter().map(move |b| (shot.clone(), b)))
        {
            let name = format!("{name}-{bg}");
            // (A shot named for warnings: the card's memory near full, a low 1 % rate.)
            let mut s = s.clone();
            if name.starts_with("warnings") {
                s.vram = Some((11_100 << 20, 11_800 << 20));
                s.rates.low1 = Some(24.0);
            }
            let (pw, ph, px) = paint::paint(&s, &c, (w, h)).expect("painted");
            let mut frame = base.clone();
            let (x0, y0) =
                config::place(c.anchor, c.offset, (pw, ph), (w, h), (14 * h).div_ceil(941));
            for y in 0..ph.min(h - y0) {
                for x in 0..pw.min(w - x0) {
                    let [r, g, b, a] = px[(y * pw + x) as usize];
                    let d = &mut frame[((y0 + y) * w + x0 + x) as usize];
                    let mix = |o: u8, c: u8| {
                        ((u32::from(c) * u32::from(a) + u32::from(o) * (255 - u32::from(a))) / 255)
                            as u8
                    };
                    *d = [mix(d[0], r), mix(d[1], g), mix(d[2], b)];
                }
            }
            std::fs::write(dir.join(format!("{name}.png")), png(w, h, &frame)).expect("written");
            // And the HUD with some of the frame around it, twice the size.
            let (cx0, cy0) = (x0.saturating_sub(24), y0.saturating_sub(24));
            let (cw, ch) = ((pw + 48).min(w - cx0), (ph + 48).min(h - cy0));
            let zoom: Vec<[u8; 3]> = (0..cw * 2 * ch * 2)
                .map(|i| {
                    let (x, y) = (i % (cw * 2) / 2, i / (cw * 2) / 2);
                    frame[((cy0 + y) * w + cx0 + x) as usize]
                })
                .collect();
            std::fs::write(
                dir.join(format!("{name}-zoom.png")),
                png(cw * 2, ch * 2, &zoom),
            )
            .expect("written");
        }
        // A P6 picture left in the folder (r6's panel, from `vx_hle`'s `perf_picture` test with
        // `REVIVE_PERF_SHOT`), made a PNG beside these for comparing.
        for entry in std::fs::read_dir(&dir).expect("the folder").flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "ppm") {
                continue;
            }
            let bytes = std::fs::read(&path).expect("read");
            let mut fields = Vec::new();
            let mut at = 0;
            while fields.len() < 4 && at < bytes.len() {
                while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                    at += 1;
                }
                let start = at;
                while at < bytes.len() && !bytes[at].is_ascii_whitespace() {
                    at += 1;
                }
                fields.push(String::from_utf8_lossy(&bytes[start..at]).into_owned());
            }
            let (Ok(pw), Ok(ph)) = (fields[1].parse::<u32>(), fields[2].parse::<u32>()) else {
                continue;
            };
            let pixels: Vec<[u8; 3]> = bytes[at + 1..]
                .chunks_exact(3)
                .take((pw * ph) as usize)
                .map(|c| [c[0], c[1], c[2]])
                .collect();
            std::fs::write(path.with_extension("png"), png(pw, ph, &pixels)).expect("written");
        }
    }

    /// A made-up game frame to preview over: a bright one (a hazy midday sky over sunlit sand,
    /// the hardest case for white text) or a dark one (a night street with a few neon lights).
    pub(crate) fn backdrop(bright: bool, w: u32, h: u32) -> Vec<[u8; 3]> {
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
                let n = ((x * 7 + y * 13) % 23) as f32;
                let rgb: [f32; 3] = if bright {
                    if fy < 0.55 {
                        let haze = (1.0 - ((fx - 0.2).powi(2) + (fy - 0.08).powi(2)).sqrt() * 1.5)
                            .max(0.0);
                        let sky = [196.0 + 36.0 * fy, 218.0 + 24.0 * fy, 246.0];
                        sky.map(|v| v + (255.0 - v) * haze)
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

    /// How long a picture of the HUD takes to paint, for each preset at two outputs: the figures
    /// change every time (as they do a few times a second in a game), so new texts are drawn.
    #[test]
    #[ignore = "a timing; run with --ignored --nocapture in an optimised build"]
    fn raster_cost() {
        let mut s = sample();
        for out in [(1920u32, 1080u32), (2560, 1440)] {
            s.output = out;
            for preset in Preset::ALL {
                let c = Config {
                    preset,
                    ..Config::default()
                };
                let mut size = (0, 0);
                let mut run = |i: u32, s: &mut Snapshot| {
                    s.rates.fps = Some(40.0 + (i % 97) as f32);
                    s.rates.frame_ms = Some(1000.0 / (40.0 + (i % 97) as f32));
                    s.gpu_busy = Some((i % 100) as f32);
                    s.cpu_load = Some((i * 7 % 100) as f32);
                    let (w, h, px) = paint::paint(s, &c, out).expect("painted");
                    size = (w, h);
                    std::hint::black_box(px);
                };
                for i in 0..10 {
                    run(i, &mut s);
                }
                let n = 200;
                let t = Instant::now();
                for i in 0..n {
                    run(10 + i, &mut s);
                }
                let us = t.elapsed().as_secs_f64() * 1e6 / f64::from(n);
                println!(
                    "hud raster {}x{} {:<10} {:>7.0} us  ({}x{} px)",
                    out.0,
                    out.1,
                    preset.key(),
                    us,
                    size.0,
                    size.1
                );
            }
        }
    }

    /// An RGB picture as a PNG file.
    fn png(w: u32, h: u32, px: &[[u8; 3]]) -> Vec<u8> {
        fn crc(data: &[u8]) -> u32 {
            let mut c = !0u32;
            for &b in data {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        0xEDB8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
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
        let mut z = vec![0u8; zlib_rs::compress_bound(raw.len())];
        let (packed, rc) = zlib_rs::compress_slice(&mut z, &raw, zlib_rs::DeflateConfig::default());
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend(w.to_be_bytes());
        ihdr.extend(h.to_be_bytes());
        ihdr.extend([8, 2, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", packed);
        chunk(&mut out, b"IEND", &[]);
        out
    }
}
