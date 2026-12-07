//! The game's settings as the runtime keeps them, read and written the way its
//! in-game menu (F10) does:
//!
//! - `<data>\7952987A\settings.ini`: every option of the runtime's `SETTINGS`
//!   table (`runtime/crates/vx-game/src/settings.rs`, compiled into the
//!   launcher as it is, see `main.rs`), under `[picture]` and `[untested]`;
//! - `menu_style.ini` beside it: the menu's look and the start options
//!   ([`START_OPTIONS`], checked against `vx-hle`'s sources by a test).
//!
//! Both are kept as their lines: a changed value replaces its one line, and
//! comments and keys this launcher does not know stay.

use std::path::{Path, PathBuf};

pub use crate::game_settings_table::{Page, SETTINGS, Setting, When};

/// The section of the settings file a page's options are in.
pub fn section(page: Page) -> &'static str {
    match page {
        Page::Picture => "picture",
        Page::Untested => "untested",
    }
}

pub fn page_title(page: Page) -> &'static str {
    match page {
        Page::Picture => "Picture",
        Page::Untested => "Untested",
    }
}

/// The settings file of a data folder.
pub fn settings_path(data: &Path) -> PathBuf {
    crate::gamedata::title_dir(data).join("settings.ini")
}

// ---------------------------------------------------------------------------
// An ini kept as its lines.

/// A line's key and value, if it is a `key = value` line (value trimmed, without an inline comment).
fn entry(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = t.split_once('=')?;
    let value = value.split([';', '#']).next().unwrap_or("");
    Some((key.trim(), value.trim()))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ini {
    lines: Vec<String>,
}

impl Ini {
    pub fn parse(text: &str) -> Ini {
        Ini {
            lines: text.lines().map(str::to_owned).collect(),
        }
    }

    pub fn load(path: &Path) -> Ini {
        Ini::parse(&std::fs::read_to_string(path).unwrap_or_default())
    }

    /// The key's value (its last line, as the runtime reads it).
    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines
            .iter()
            .rev()
            .find_map(|l| entry(l).filter(|(k, _)| *k == key).map(|(_, v)| v))
    }

    /// `key = value` in place of the key's last line; a key the file does not
    /// have goes at the end of its section (a section it does not have at the
    /// end of the file), or at the end without a section.
    pub fn set(&mut self, key: &str, value: &str, section: Option<&str>) {
        let line = format!("{key} = {value}");
        if let Some(i) = self.lines.iter().rposition(|l| entry(l).is_some_and(|(k, _)| k == key)) {
            self.lines[i] = line;
            return;
        }
        let Some(section) = section else {
            self.lines.push(line);
            return;
        };
        let header = format!("[{section}]");
        match self.lines.iter().position(|l| l.trim() == header) {
            Some(start) => {
                let end = self.lines[start + 1..]
                    .iter()
                    .position(|l| l.trim().starts_with('['))
                    .map_or(self.lines.len(), |n| start + 1 + n);
                let after = (start + 1..end)
                    .rev()
                    .find(|&i| entry(&self.lines[i]).is_some())
                    .unwrap_or(start);
                self.lines.insert(after + 1, line);
            }
            None => {
                self.lines.push(String::new());
                self.lines.push(header);
                self.lines.push(line);
            }
        }
    }

    /// Every line of the key taken out.
    pub fn remove(&mut self, key: &str) {
        self.lines.retain(|l| !entry(l).is_some_and(|(k, _)| k == key));
    }

    pub fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        text.push('\n');
        text
    }

    /// Written through a new file put in its place, as the runtime writes its files.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let new = path.with_extension("ini.new");
        std::fs::write(&new, self.text())?;
        std::fs::rename(&new, path)
    }
}

// ---------------------------------------------------------------------------
// The settings file.

/// The values an option takes, for its help (as the runtime's file comments say them).
pub fn values(setting: &Setting) -> String {
    let numbers: Vec<Option<i64>> = setting
        .choices
        .iter()
        .map(|c| c.text.parse::<i64>().ok().filter(|&n| n as f64 == c.value))
        .collect();
    let consecutive = numbers.len() > 4
        && numbers.iter().all(Option::is_some)
        && numbers.windows(2).all(|w| w[1].unwrap() == w[0].unwrap() + 1);
    if consecutive {
        return format!(
            "default, {} to {}",
            setting.choices[0].text,
            setting.choices[setting.choices.len() - 1].text
        );
    }
    let mut out = String::from("default");
    for c in setting.choices {
        out.push_str(", ");
        out.push_str(c.text);
    }
    out
}

/// When a change takes effect.
pub fn when(when: When) -> String {
    match when {
        When::Now => "Takes effect at once.".into(),
        When::Reset => "Takes effect at once: the title makes its renderer's resources again.".into(),
        When::Start(why) => format!("Takes effect at the next start ({why})."),
    }
}

/// What `default` means for an option: the title's own value, or the runtime's choice for one of its own options.
pub fn default_meaning(s: &Setting) -> String {
    match s.target.layer_default() {
        Some(d) => d.to_owned(),
        None => "the title's own".into(),
    }
}

/// The choice a value in the file stands for: `Some(None)` for `default`,
/// `Some(Some(i))` for the option's i-th choice (by its text or its number),
/// `None` for a value the runtime ignores.
pub fn parse_value(s: &Setting, value: &str) -> Option<Option<usize>> {
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    if let Some(i) = s.choices.iter().position(|c| c.text.eq_ignore_ascii_case(value)) {
        return Some(Some(i));
    }
    let n = value.parse::<f64>().ok()?;
    s.choices.iter().position(|c| (c.value - n).abs() < 1e-4).map(Some)
}

/// The file as the runtime writes it when there is none: every option at
/// default, with its comment (`vx-hle` `settings::file::default_text`).
pub fn default_text() -> String {
    let mut out = String::from(
        "; The compatibility layer's settings for this title: the title's graphics settings, which the
; console build has no menu for, and the layer's own options.
;
; `default` leaves the title's own value (the layer's, for one of the layer's options): with every key at
; default this file changes nothing. The menu over the game (F10) shows the same options and writes
; each change here at once, keeping these comments. An environment variable that sets the same thing
; (each option's comment names it) wins over this file. Unknown keys and values not listed are
; reported in the log and ignored.
",
    );
    for page in [Page::Picture, Page::Untested] {
        out.push('\n');
        match page {
            Page::Picture => out.push_str("; Settings whose effect was read in the title's code.\n"),
            Page::Untested => out.push_str(
                "; Untested: settings the title reads whose effect on this host is not known. Quality levels:\n\
                 ; low, medium, high, ultra.\n",
            ),
        }
        out.push_str(&format!("[{}]\n", section(page)));
        for s in SETTINGS.iter().filter(|s| s.page == page) {
            out.push('\n');
            out.push_str(&format!("; {}. {}\n", s.label, s.about));
            let mut tail = format!("Values: {}. {}", values(s), when(s.when));
            if let Some(var) = s.env {
                tail.push_str(&format!(" {var} wins over it."));
            }
            out.push_str(&format!("; {tail}\n"));
            out.push_str(&format!("{} = default\n", s.key));
        }
    }
    out
}

/// The settings file of a data folder, as the runtime would read it (its default text when there is none yet).
pub fn load_settings(data: &Path) -> Ini {
    let p = settings_path(data);
    if p.is_file() {
        Ini::load(&p)
    } else {
        Ini::parse(&default_text())
    }
}

// ---------------------------------------------------------------------------
// The menu's own file: its look and the start options.

/// One key of `menu_style.ini`.
pub struct StartOption {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    /// Its values as kept and their names.
    pub values: &'static [(&'static str, &'static str)],
    /// The value in effect when the key is not there.
    pub default: &'static str,
    /// The default is written too (else choosing it takes the key out, as the menu does).
    pub keep: bool,
    /// The variable or command-line option that goes first.
    pub first: Option<&'static str>,
}

const OFF_ON: &[(&str, &str)] = &[("0", "off"), ("1", "on")];

/// The menu's look first, then the start options in the menu's order (`vx-hle`
/// `settings::extra::STARTS`, the ones kept in this file).
pub const START_OPTIONS: &[StartOption] = &[
    StartOption {
        key: "style",
        label: "Menu look",
        help: "The look of the menu over the game (F10): VictoryX's, or the classic panel. The launcher writes \
               the VictoryX look when the file has none.",
        values: &[("new", "VictoryX"), ("classic", "classic")],
        default: "classic",
        keep: true,
        first: None,
    },
    StartOption {
        key: "see",
        label: "Menu see-through",
        help: "How much of the game shows through the VictoryX look's background, in percent.",
        values: &[
            ("0", "0%"),
            ("10", "10%"),
            ("20", "20%"),
            ("30", "30%"),
            ("40", "40%"),
            ("50", "50%"),
            ("60", "60%"),
            ("70", "70%"),
            ("80", "80%"),
        ],
        default: "20",
        keep: false,
        first: None,
    },
    StartOption {
        key: "text",
        label: "Menu text size",
        help: "The size of the VictoryX look's text.",
        values: &[
            ("small", "small"),
            ("medium", "medium"),
            ("large", "large"),
            ("xlarge", "extra large"),
        ],
        default: "small",
        keep: false,
        first: None,
    },
    StartOption {
        key: "console",
        label: "Console",
        help: "The console the title sees at the next start, as the menu's switch sets it. The launcher's Console \
               (Play card) passes --console when it is not auto, and that wins.",
        values: &[("", "not chosen"), ("series-x", "Series X"), ("series-s", "Series S")],
        default: "",
        keep: false,
        first: Some("--console"),
    },
    StartOption {
        key: "controls",
        label: "Input mode",
        help: "Which input the game takes: both gamepad and keyboard/mouse together (auto), keyboard and mouse \
               only, or gamepad only.",
        values: &[("auto", "auto"), ("mnk", "keyboard & mouse"), ("pad", "gamepad")],
        default: "auto",
        keep: false,
        first: Some("VICTORYX_CONTROLS"),
    },
    StartOption {
        key: "prompts",
        label: "Button prompts",
        help: "The button pictures: key caps without a pad, PlayStation symbols with a DualSense, else Xbox (auto); \
               or always the ones chosen.",
        values: &[
            ("auto", "auto"),
            ("xbox", "Xbox"),
            ("playstation", "PlayStation"),
            ("keys", "keys"),
        ],
        default: "auto",
        keep: false,
        first: Some("VICTORYX_PROMPTS"),
    },
    StartOption {
        key: "ds_triggers",
        label: "DualSense triggers",
        help: "The title's adaptive-trigger effects and trigger rumble on a DualSense, over USB and Bluetooth: \
               on while a PlayStation pad is connected (auto), always, or never.",
        values: &[("auto", "auto"), ("1", "on"), ("0", "off")],
        default: "auto",
        keep: false,
        first: Some("VICTORYX_DS_TRIGGERS"),
    },
    StartOption {
        key: "ds_trigger_strength",
        label: "DualSense trigger strength",
        help: "How strong the adaptive triggers push back, as the console's trigger effect intensity setting.",
        values: &[
            ("strong", "strong"),
            ("medium", "medium"),
            ("weak", "weak"),
            ("off", "off"),
        ],
        default: "strong",
        keep: false,
        first: Some("VICTORYX_DS_TRIGGER_STRENGTH"),
    },
    StartOption {
        key: "ds_lightbar",
        label: "DualSense light bar",
        help: "The DualSense's light bar: the game's own light effects, a fixed colour, or off.",
        values: &[
            ("dynamic", "the game's"),
            ("off", "off"),
            ("blue", "blue"),
            ("red", "red"),
            ("amber", "amber"),
            ("magenta", "magenta"),
            ("white", "white"),
        ],
        default: "dynamic",
        keep: false,
        first: Some("VICTORYX_DS_LIGHTBAR"),
    },
    StartOption {
        key: "ds_haptics",
        label: "DualSense haptics",
        help: "The game's haptics sound to the DualSense's actuators over USB (the pad's speaker stays silent).",
        values: &[("auto", "auto"), ("1", "on"), ("0", "off")],
        default: "auto",
        keep: false,
        first: Some("VICTORYX_DS_HAPTICS"),
    },
    StartOption {
        key: "haptics_gain",
        label: "DualSense haptics strength",
        help: "The actuators' gain for the haptics over USB.",
        values: &[
            ("8", "+8 dB"),
            ("0", "0 dB"),
            ("4", "+4 dB"),
            ("6", "+6 dB"),
            ("10", "+10 dB"),
            ("12", "+12 dB"),
            ("14", "+14 dB"),
        ],
        default: "8",
        keep: false,
        first: Some("VICTORYX_HAPTICS_GAIN_DB"),
    },
    StartOption {
        key: "mfg_unlocker",
        label: "MFG unlocker",
        help: "Loads winmm.dll from mfg\\ beside victory.exe before DLSS starts, to unlock DLSS frame generation on \
               RTX 30 cards.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("VICTORYX_MFG_UNLOCKER"),
    },
    StartOption {
        key: "fg_backend",
        label: "Frame generation pacing",
        help: "Who presents and paces DLSS's generated frames: the runtime's own pacer, or NVIDIA Streamline \
               (its DLLs in a streamline folder beside victory.exe). NVIDIA cards only.",
        values: &[("ngx", "own"), ("streamline", "Streamline")],
        default: "ngx",
        keep: false,
        first: Some("VICTORYX_FG_BACKEND"),
    },
    StartOption {
        key: "perf_overlay",
        label: "Performance panel",
        help: "The performance panel (F9) at the start: off, small or medium. F9 goes through small, medium, \
               large and off while playing.",
        values: &[("0", "off"), ("mini", "small"), ("1", "medium")],
        default: "0",
        keep: false,
        first: Some("VICTORYX_PERF_OVERLAY"),
    },
    StartOption {
        key: "advisor",
        label: "Advisor",
        help: "The runtime's checks of this PC at the start (the NVIDIA shader heap and the like), with advice.",
        values: &[("1", "on"), ("0", "off")],
        default: "1",
        keep: false,
        first: Some("VICTORYX_NO_ADVISOR"),
    },
    StartOption {
        key: "panel_scale",
        label: "Panel size",
        help: "How large the performance panels and their letters are.",
        values: &[
            ("50", "50%"),
            ("60", "60%"),
            ("70", "70%"),
            ("80", "80%"),
            ("90", "90%"),
            ("100", "100%"),
            ("110", "110%"),
            ("120", "120%"),
            ("130", "130%"),
            ("140", "140%"),
            ("150", "150%"),
        ],
        default: "50",
        keep: false,
        first: Some("VICTORYX_PANEL_SCALE"),
    },
    StartOption {
        key: "panel_corner",
        label: "Panel corner",
        help: "The corner the small and medium performance panels sit in.",
        values: &[
            ("top-left", "top left"),
            ("top-right", "top right"),
            ("bottom-left", "bottom left"),
            ("bottom-right", "bottom right"),
        ],
        default: "top-left",
        keep: false,
        first: Some("VICTORYX_PANEL_CORNER"),
    },
    StartOption {
        key: "panel_opacity",
        label: "Panel background",
        help: "How solid the background behind the medium and large performance panels is.",
        values: &[
            ("50", "50%"),
            ("0", "0%"),
            ("25", "25%"),
            ("75", "75%"),
            ("100", "100%"),
        ],
        default: "50",
        keep: false,
        first: Some("VICTORYX_PANEL_OPACITY"),
    },
    StartOption {
        key: "panel_color",
        label: "Panel colour",
        help: "The colour of the background behind the performance panels.",
        values: &[
            ("black", "black"),
            ("plum", "plum"),
            ("graphite", "graphite"),
            ("navy", "navy"),
            ("petrol", "petrol"),
            ("forest", "forest"),
            ("wine", "wine"),
            ("violet", "violet"),
            ("brown", "brown"),
            ("midnight", "midnight"),
        ],
        default: "black",
        keep: false,
        first: Some("VICTORYX_PANEL_COLOR"),
    },
    StartOption {
        key: "panel_small_detail",
        label: "Small panel detail",
        help: "The frame time and the 1% low after the frame rate in the small performance panel.",
        values: &[("1", "on"), ("0", "off")],
        default: "1",
        keep: false,
        first: Some("VICTORYX_PANEL_SMALL_DETAIL"),
    },
    StartOption {
        key: "display_mode",
        label: "Window",
        help: "The window at the start: a window, or borderless over the whole screen (Alt+Enter switches in game).",
        values: &[("windowed", "windowed"), ("borderless", "borderless")],
        default: "windowed",
        keep: false,
        first: Some("VICTORYX_DISPLAY_MODE"),
    },
    StartOption {
        key: "stretch",
        label: "Stretch",
        help: "The picture stretched to the window's shape instead of kept at its own.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("VICTORYX_STRETCH"),
    },
    StartOption {
        key: "stream_budget",
        label: "Stream budget",
        help: "The title's budget for streamed textures and geometry, lower than the console's own (6236 MB as a \
               Series X, 3977 as a Series S): for a card whose memory fills. The launcher's stream budget on auto \
               uses this one when it is set.",
        values: &[
            ("", "the console's own"),
            ("2000", "2000 MB"),
            ("3000", "3000 MB"),
            ("4000", "4000 MB"),
            ("5000", "5000 MB"),
            ("6000", "6000 MB"),
        ],
        default: "",
        keep: false,
        first: Some("--stream-budget"),
    },
    StartOption {
        key: "card_budget",
        label: "Card budget",
        help: "The budget of the card's memory the runtime goes by, in place of the system's where it is lower: \
               for a card other programs share, or to run as a smaller card.",
        values: &[
            ("", "the system's"),
            ("4096", "4096 MB"),
            ("6144", "6144 MB"),
            ("8192", "8192 MB"),
            ("10240", "10240 MB"),
            ("12288", "12288 MB"),
        ],
        default: "",
        keep: false,
        first: Some("--card-budget"),
    },
];

/// The menu's own file of a data folder.
pub fn menu_path(data: &Path) -> PathBuf {
    crate::gamedata::menu_style_ini(data)
}

/// `style = new` (the VictoryX look of the F10 menu) when the menu's file has no style yet.
pub fn ensure_new_style(data: &Path) -> std::io::Result<bool> {
    let path = menu_path(data);
    let mut ini = Ini::load(&path);
    if ini.get("style").is_some() {
        return Ok(false);
    }
    ini.set("style", "new", None);
    ini.save(&path)?;
    Ok(true)
}

/// A start option set in an ini: the default taken out unless it is kept.
pub fn set_start(ini: &mut Ini, o: &StartOption, value: &str) {
    if (value == o.default && !o.keep) || value.is_empty() {
        ini.remove(o.key);
    } else {
        ini.set(o.key, value, None);
    }
}

/// The value of a start option in effect for a file (its default when not there).
pub fn start_value<'a>(ini: &'a Ini, o: &'a StartOption) -> &'a str {
    ini.get(o.key).filter(|v| !v.is_empty()).unwrap_or(o.default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtimes_table_is_here_with_its_pages() {
        assert!(SETTINGS.len() >= 100, "{}", SETTINGS.len());
        assert!(
            SETTINGS
                .iter()
                .any(|s| s.page == Page::Picture && s.key == "frame_rate")
        );
        assert!(SETTINGS.iter().any(|s| s.page == Page::Untested));
        let text = default_text();
        let ini = Ini::parse(&text);
        for s in SETTINGS {
            assert_eq!(ini.get(s.key), Some("default"), "{}", s.key);
        }
    }

    #[test]
    fn a_change_keeps_comments_and_unknown_keys() {
        let mut ini = Ini::parse("; mine\n[picture]\nframe_rate = default ; cap\nmy_key = 3\n\n[untested]\ntaa = 1\n");
        ini.set("frame_rate", "60", Some("picture"));
        ini.set("upscaler", "fsr", Some("picture"));
        ini.set("water_quality", "high", Some("untested"));
        ini.set("new_section_key", "1", Some("other"));
        assert_eq!(
            ini.text(),
            "; mine\n[picture]\nframe_rate = 60\nmy_key = 3\nupscaler = fsr\n\n[untested]\ntaa = 1\nwater_quality = high\n\n[other]\nnew_section_key = 1\n"
        );
        assert_eq!(ini.get("my_key"), Some("3"));
    }

    #[test]
    fn values_read_as_the_runtime_reads_them() {
        let fr = SETTINGS.iter().find(|s| s.key == "frame_rate").unwrap();
        assert_eq!(parse_value(fr, "DEFAULT"), Some(None));
        assert_eq!(parse_value(fr, "60"), Some(Some(2)));
        assert_eq!(parse_value(fr, "60.0"), Some(Some(2)));
        assert_eq!(parse_value(fr, "61"), None);
    }

    #[test]
    fn menu_file_gets_the_new_look_once_and_keeps_the_rest() {
        let d = std::env::temp_dir().join(format!("vx-menu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(ensure_new_style(&d).unwrap());
        assert_eq!(Ini::load(&menu_path(&d)).get("style"), Some("new"));
        // Classic chosen in the menu stays classic.
        std::fs::write(menu_path(&d), "console = series-s\nstyle = classic\nzzz = 1\n").unwrap();
        assert!(!ensure_new_style(&d).unwrap());
        let mut ini = Ini::load(&menu_path(&d));
        let o = |k| START_OPTIONS.iter().find(|o| o.key == k).unwrap();
        set_start(&mut ini, o("prompts"), "auto");
        set_start(&mut ini, o("ds_triggers"), "1");
        set_start(&mut ini, o("console"), "");
        set_start(&mut ini, o("style"), "classic");
        assert_eq!(ini.text(), "style = classic\nzzz = 1\nds_triggers = 1\n");
        assert_eq!(start_value(&ini, o("prompts")), "auto");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The start options are the runtime's: every one kept in the menu's file
    /// (`vx-hle` `settings/extra.rs` STARTS, `Store::Menu`) is here with its
    /// values, first the default, and the look's keys are the menu's.
    #[test]
    fn start_options_match_the_runtime_sources() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtime/crates/vx-hle/src/settings");
        let Ok(extra) = std::fs::read_to_string(root.join("extra.rs")) else {
            eprintln!("runtime sources not found; skipped");
            return;
        };
        let menu = std::fs::read_to_string(root.join("menu.rs")).unwrap();
        let look = std::fs::read_to_string(root.join("look.rs")).unwrap();
        let ours = |k: &str| START_OPTIONS.iter().find(|o| o.key == k);
        // Each `Start { key: "...", store: Store::Menu, values: ..., first: ... }`.
        let mut seen = 0;
        for part in extra.split("Start {").skip(1) {
            if !part.contains("Store::Menu") {
                continue;
            }
            let key = part.split("key: \"").nth(1).and_then(|r| r.split('"').next()).unwrap();
            // An action of the menu (apply or restore a preset): nothing of it is kept.
            if key == "graphics_preset" || key == "panel_shown" {
                continue;
            }
            let o = ours(key).unwrap_or_else(|| panic!("start option {key} is missing here"));
            let vals = part.split("values:").nth(1).unwrap();
            let vals = &vals[..vals.find("first:").unwrap_or(vals.len())];
            let theirs: Vec<String> = if vals.trim_start().starts_with("OFF_ON") {
                vec!["0".into(), "1".into()]
            } else if vals.trim_start().starts_with("ON_OFF") {
                vec!["1".into(), "0".into()]
            } else {
                vals.split("(\"")
                    .skip(1)
                    .filter_map(|v| v.split('"').next())
                    .map(str::to_owned)
                    .collect()
            };
            let mut mine: Vec<String> = o.values.iter().map(|(v, _)| (*v).to_owned()).collect();
            // Ours: the default first too.
            assert_eq!(theirs.first().map(String::as_str), Some(o.default), "{key}: default");
            let mut t = theirs.clone();
            t.sort();
            mine.sort();
            assert_eq!(t, mine, "{key}: values");
            let first = part.split("first: Some(\"").nth(1).and_then(|r| r.split('"').next());
            assert_eq!(first, o.first, "{key}: what goes first");
            seen += 1;
        }
        assert_eq!(seen, 20, "start options kept in the menu's file");
        // The look's keys.
        assert!(menu.contains("value(s, \"style\").as_deref() != Some(\"new\")"));
        assert!(menu.contains("Some(\"series-s\") => true"));
        assert!(menu.contains("SEES: [u8; 9] = [0, 10, 20, 30, 40, 50, 60, 70, 80]"));
        assert!(menu.contains("SEE_DEFAULT: u8 = 20"));
        for (v, _) in ours("text").unwrap().values {
            assert!(look.contains(&format!("(\"{v}\", \"look.text.")), "text {v}");
        }
        assert!(look.contains("TEXTS: [(&str, &str, f32); 4]"));
    }
}
