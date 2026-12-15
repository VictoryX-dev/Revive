//! The runtime's mouse & keyboard file, `controls.ini`, read and written the way the runtime
//! (vx-hle `modules/gameinput/mouse.rs`) and its F10 Controls tab do:
//!
//! - which file: the first that can be read of the runtime's own places (`VICTORYX_CONTROLS_INI`,
//!   the ReVIve folder, its `data\<title>\`, the runtime's folder, its working folder, the title's
//!   data folder); a new file goes where the runtime saves one;
//! - the key names: the runtime's `parse_vk` and `vk_name` (every name it reads, written as it
//!   writes them: `Space`, `Mouse4`, `NumAdd`), several keys joined by `, `, `none` for unbound;
//! - the profiles: Classic PC is the runtime's `CLASSIC_PRESET`, Modern PC is a file without
//!   binding keys (every control at its built-in default, `CONTROLS`' `default_text`), Custom is
//!   any edit; a profile is recognised from the bindings as the runtime's `infer_profile` does;
//! - writing: a changed key replaces its one line (its aliases go), comments and unknown lines
//!   stay; switching to a preset removes every binding line first, as `apply_profile_to` does.
//!
//! The tables are the runtime's, copied: a test reads `mouse.rs` and checks them line by line.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One control of the file: its key, the older names it also answers to, its built-in default
/// (the Modern PC layout), the page's tab, and what it does in plain words.
pub struct Control {
    pub key: &'static str,
    pub aliases: &'static [&'static str],
    pub default: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub pad: &'static str,
}

const fn c(
    key: &'static str,
    aliases: &'static [&'static str],
    default: &'static str,
    group: &'static str,
    label: &'static str,
    pad: &'static str,
) -> Control {
    Control { key, aliases, default, group, label, pad }
}

/// Every binding of the file, in the page's order. `default` is the runtime's (`CONTROLS`'
/// `default_text`, and for the extra keys `build_bindings`' own defaults).
pub const CONTROLS: &[Control] = &[
    c("move_up", &["moveup"], "W", "foot", "Move forward / gas", "Left stick"),
    c("move_down", &["movedown"], "S", "foot", "Move back / brake", "Left stick"),
    c("move_left", &["moveleft"], "A", "foot", "Move left / steer left", "Left stick"),
    c("move_right", &["moveright"], "D", "foot", "Move right / steer right", "Left stick"),
    c("walk", &[], "none", "foot", "Walk (hold)", "Left stick, shortened"),
    c("sprint", &["a"], "Shift", "foot", "Jump / confirm", "A"),
    c("jump", &["x"], "Space", "foot", "Melee", "X"),
    c("crouch", &["ls"], "Ctrl", "foot", "Sprint / horn", "LS"),
    c("reload", &["b"], "R", "foot", "Crouch / back", "B"),
    c("enter_vehicle", &["y"], "F", "foot", "Enter or exit a vehicle", "Y"),
    c("interact", &[], "E", "foot", "Interact", "D-pad right"),
    c("weapon_wheel", &["lb"], "Tab", "foot", "Weapon wheel (hold)", "LB"),
    c("cover", &["rb"], "Q", "foot", "Take cover / next panel", "RB"),
    c("look_behind", &["rs"], "C", "foot", "Look behind", "RS"),
    c("focus", &[], "CapsLock", "foot", "Focus / special", "LS + RS"),
    c("aim_key", &["lt"], "Z", "foot", "Aim (key)", "LT"),
    c("shoot_key", &["rt"], "X", "foot", "Shoot (key)", "RT"),
    c("right_stick_mouse", &["rightstickmouse"], "Alt", "foot", "Mouse steers the right stick (hold)", "Right stick"),
    c("left_stick_drag", &[], "none", "foot", "Puzzle drag, left stick (hold)", "Left stick"),
    c("right_stick_drag", &[], "none", "foot", "Puzzle drag, right stick (hold)", "Right stick"),
    c("handbrake", &[], "Space", "vehicle", "Handbrake", "A"),
    c("horn", &[], "none", "vehicle", "Horn (hold)", "LS"),
    c("radio_wheel", &[], "none", "vehicle", "Radio / vehicle menu", "D-pad left"),
    c("headlights", &[], "none", "vehicle", "Headlights", "B"),
    c("flight_throttle_up", &[], "none", "flight", "Throttle up / climb", "RT"),
    c("flight_throttle_down", &[], "none", "flight", "Throttle down / descend", "LT"),
    c("flight_pitch_down", &[], "none", "flight", "Nose down", "Left stick"),
    c("flight_pitch_up", &[], "none", "flight", "Nose up", "Left stick"),
    c("flight_roll_left", &[], "none", "flight", "Roll left", "Left stick"),
    c("flight_roll_right", &[], "none", "flight", "Roll right", "Left stick"),
    c("flight_yaw_left", &[], "none", "flight", "Yaw left", "X"),
    c("flight_yaw_right", &[], "none", "flight", "Yaw right", "B"),
    c("flight_fire", &[], "none", "flight", "Fire", "RB"),
    c("flight_gear", &[], "none", "flight", "Landing gear", "L3"),
    c("confirm", &[], "Enter", "menus", "Confirm", "A"),
    c("cancel", &[], "Backspace", "menus", "Back / cancel", "B"),
    c("menu", &["start"], "Esc", "menus", "Pause / menu", "Menu"),
    c("pause", &[], "P", "menus", "Pause", "Menu"),
    c("view", &["back", "select"], "V", "menus", "Camera / view", "View"),
    c("map", &[], "M", "menus", "Map", "Menu"),
    c("dpad_up", &["dpadup"], "Up", "menus", "D-pad up / phone", "D-pad"),
    c("dpad_down", &["dpaddown"], "Down", "menus", "D-pad down", "D-pad"),
    c("dpad_left", &["dpadleft"], "Left", "menus", "D-pad left", "D-pad"),
    c("dpad_right", &["dpadright"], "Right", "menus", "D-pad right", "D-pad"),
];

/// The runtime's `CLASSIC_PRESET` (the Classic PC profile, the default).
pub const CLASSIC: &[(&str, &str)] = &[
    ("move_up", "W"),
    ("move_down", "S"),
    ("move_left", "A"),
    ("move_right", "D"),
    ("walk", "G"),
    ("sprint", "SPACE"),
    ("jump", "B"),
    ("crouch", "SHIFT"),
    ("reload", "CTRL"),
    ("enter_vehicle", "F, E"),
    ("interact", "none"),
    ("weapon_wheel", "TAB"),
    ("cover", "Q, MOUSE3"),
    ("look_behind", "C"),
    ("focus", "CAPSLOCK"),
    ("confirm", "ENTER"),
    ("cancel", "BACKSPACE"),
    ("view", "V, M"),
    ("menu", "ESC"),
    ("pause", "P"),
    ("map", "none"),
    ("dpad_up", "UP, T"),
    ("dpad_down", "DOWN"),
    ("dpad_left", "LEFT"),
    ("dpad_right", "RIGHT"),
    ("aim_key", "Z"),
    ("shoot_key", "X"),
    ("handbrake", "SPACE"),
    ("right_stick_mouse", "ALT"),
    ("horn", "G"),
    ("radio_wheel", "Q"),
    ("headlights", "H"),
    ("left_stick_drag", "MOUSE4"),
    ("right_stick_drag", "R, MOUSE5"),
    ("flight_throttle_up", "NUMADD"),
    ("flight_throttle_down", "NUMSUBTRACT"),
    ("flight_yaw_left", "Q, NUM7"),
    ("flight_yaw_right", "E, NUM9"),
    ("flight_pitch_down", "W, NUM8"),
    ("flight_pitch_up", "S, NUM5"),
    ("flight_roll_left", "A, NUM4"),
    ("flight_roll_right", "D, NUM6"),
    ("flight_fire", "SPACE, NUM0"),
    ("flight_gear", "G"),
];

/// The runtime's `PRESET_ADDITIONS`: Classic keys a Classic file may lack and still be Classic.
const PRESET_ADDITIONS: &[&str] = &[
    "left_stick_drag",
    "right_stick_drag",
    "flight_throttle_up",
    "flight_throttle_down",
    "flight_yaw_left",
    "flight_yaw_right",
    "flight_pitch_down",
    "flight_pitch_up",
    "flight_roll_left",
    "flight_roll_right",
    "flight_fire",
    "flight_gear",
];

/// Every key name the runtime reads (`parse_vk`), with its virtual key.
const NAMES: &[(&[&str], u8)] = &[
    (&["MOUSE1", "LMB", "LEFTMOUSE"], 0x01),
    (&["MOUSE2", "RMB", "RIGHTMOUSE"], 0x02),
    (&["MOUSE3", "MMB"], 0x04),
    (&["MOUSE4", "XBUTTON1"], 0x05),
    (&["MOUSE5", "XBUTTON2"], 0x06),
    (&["SPACE", "SPACEBAR"], 0x20),
    (&["SHIFT"], 0x10),
    (&["LSHIFT", "LEFT_SHIFT", "LEFTSHIFT"], 0xA0),
    (&["RSHIFT", "RIGHT_SHIFT", "RIGHTSHIFT"], 0xA1),
    (&["CTRL", "CONTROL"], 0x11),
    (&["LCTRL", "LCONTROL", "LEFT_CTRL", "LEFTCTRL"], 0xA2),
    (&["RCTRL", "RCONTROL", "RIGHT_CTRL", "RIGHTCTRL"], 0xA3),
    (&["ALT", "MENU"], 0x12),
    (&["LALT", "LMENU", "LEFT_ALT", "LEFTALT"], 0xA4),
    (&["RALT", "RMENU", "RIGHT_ALT", "RIGHTALT"], 0xA5),
    (&["TAB"], 0x09),
    (&["ENTER", "RETURN"], 0x0D),
    (&["ESC", "ESCAPE"], 0x1B),
    (&["BACKSPACE", "BACK"], 0x08),
    (&["UP", "ARROW_UP"], 0x26),
    (&["DOWN", "ARROW_DOWN"], 0x28),
    (&["LEFT", "ARROW_LEFT"], 0x25),
    (&["RIGHT", "ARROW_RIGHT"], 0x27),
    (&["CAPSLOCK", "CAPS"], 0x14),
    (&["INSERT", "INS"], 0x2D),
    (&["DELETE", "DEL"], 0x2E),
    (&["HOME"], 0x24),
    (&["END"], 0x23),
    (&["PAGEUP", "PGUP"], 0x21),
    (&["PAGEDOWN", "PGDN"], 0x22),
    (&["F1"], 0x70),
    (&["F2"], 0x71),
    (&["F3"], 0x72),
    (&["F4"], 0x73),
    (&["F5"], 0x74),
    (&["F6"], 0x75),
    (&["F7"], 0x76),
    (&["F8"], 0x77),
    (&["F9"], 0x78),
    (&["F10"], 0x79),
    (&["F11"], 0x7A),
    (&["F12"], 0x7B),
    (&["NUM0", "NUMPAD0"], 0x60),
    (&["NUM1", "NUMPAD1"], 0x61),
    (&["NUM2", "NUMPAD2"], 0x62),
    (&["NUM3", "NUMPAD3"], 0x63),
    (&["NUM4", "NUMPAD4"], 0x64),
    (&["NUM5", "NUMPAD5"], 0x65),
    (&["NUM6", "NUMPAD6"], 0x66),
    (&["NUM7", "NUMPAD7"], 0x67),
    (&["NUM8", "NUMPAD8"], 0x68),
    (&["NUM9", "NUMPAD9"], 0x69),
    (&["NUMMULTIPLY", "NUMPADMULTIPLY", "NUM*"], 0x6A),
    (&["NUMADD", "NUMPADADD", "NUMPLUS", "NUM+"], 0x6B),
    (&["NUMSUBTRACT", "NUMPADSUBTRACT", "NUMMINUS", "NUM-"], 0x6D),
    (&["NUMDECIMAL", "NUMPADDECIMAL", "NUM."], 0x6E),
    (&["NUMDIVIDE", "NUMPADDIVIDE", "NUM/"], 0x6F),
    (&["MINUS", "-"], 0xBD),
    (&["EQUALS", "PLUS", "="], 0xBB),
    (&["COMMA", ","], 0xBC),
    (&["PERIOD", "DOT", "."], 0xBE),
    (&["SLASH", "/"], 0xBF),
    (&["SEMICOLON", ";"], 0xBA),
    (&["LBRACKET", "["], 0xDB),
    (&["RBRACKET", "]"], 0xDD),
    (&["BACKSLASH", "\\"], 0xDC),
    (&["GRAVE", "TILDE", "`"], 0xC0),
    (&["QUOTE", "'"], 0xDE),
];

/// A key name's virtual key, as the runtime's `parse_vk` reads it.
pub fn parse_vk(name: &str) -> Option<u8> {
    let s = name.trim().to_ascii_uppercase();
    if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(s.as_bytes()[0]);
    }
    if let Some(hex) = s.strip_prefix("0X") {
        return u8::from_str_radix(hex, 16).ok();
    }
    NAMES.iter().find(|(n, _)| n.contains(&s.as_str())).map(|(_, vk)| *vk)
}

/// A virtual key's name as the runtime writes it (`vk_name`).
pub fn vk_name(vk: u8) -> String {
    if vk.is_ascii_uppercase() || vk.is_ascii_digit() {
        return (vk as char).to_string();
    }
    let fixed = match vk {
        0x01 => "Mouse1",
        0x02 => "Mouse2",
        0x04 => "Mouse3",
        0x05 => "Mouse4",
        0x06 => "Mouse5",
        0x20 => "Space",
        0x10 => "Shift",
        0xA0 => "LShift",
        0xA1 => "RShift",
        0x11 => "Ctrl",
        0xA2 => "LCtrl",
        0xA3 => "RCtrl",
        0x12 => "Alt",
        0xA4 => "LAlt",
        0xA5 => "RAlt",
        0x09 => "Tab",
        0x0D => "Enter",
        0x1B => "Esc",
        0x08 => "Backspace",
        0x26 => "Up",
        0x28 => "Down",
        0x25 => "Left",
        0x27 => "Right",
        0x14 => "CapsLock",
        0x2D => "Insert",
        0x2E => "Delete",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x6A => "NumMultiply",
        0x6B => "NumAdd",
        0x6D => "NumSubtract",
        0x6E => "NumDecimal",
        0x6F => "NumDivide",
        0xBD => "Minus",
        0xBB => "Equals",
        0xBC => "Comma",
        0xBE => "Period",
        0xBF => "Slash",
        0xBA => "Semicolon",
        0xDB => "LBracket",
        0xDD => "RBracket",
        0xDC => "Backslash",
        0xC0 => "Grave",
        0xDE => "Quote",
        0x70..=0x7B => return format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => return format!("Num{}", vk - 0x60),
        other => return format!("0x{other:02X}"),
    };
    fixed.to_owned()
}

/// A binding's text as key names (`none` and unknown names give none), each name once.
pub fn keys_of(text: &str) -> Vec<String> {
    let t = text.trim();
    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("unbound") {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for part in t.split(',') {
        if let Some(vk) = parse_vk(part) {
            let n = vk_name(vk);
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

/// Key names as the file keeps them: `A, B`, or `none`.
pub fn text_of(keys: &[String]) -> String {
    let names: Vec<String> = keys.iter().filter_map(|k| parse_vk(k)).map(vk_name).collect();
    if names.is_empty() { "none".to_owned() } else { names.join(", ") }
}

// ---------------------------------------------------------------------------------------------
// The file as lines.

/// `key = value` entries (lower-case keys, the last one wins), as the runtime's `parse_ini_text`.
pub fn entries(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.trim_start_matches('\u{FEFF}').lines() {
        let t = line.split([';', '#']).next().unwrap_or("").trim();
        if t.is_empty() || t.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let key = k.trim().trim_start_matches('\u{FEFF}').to_ascii_lowercase();
            let val = v.trim().to_owned();
            if !key.is_empty() && !val.is_empty() {
                out.insert(key, val);
            }
        }
    }
    out
}

/// `key = value` set in place (the runtime's `upsert_ini_key`): the first line of `key` or an
/// alias is replaced, later ones go, comments and other lines stay; a new key goes at the end.
pub fn upsert(text: &str, key: &str, aliases: &[&str], value: &str) -> String {
    let hit = |k: &str| k.eq_ignore_ascii_case(key) || aliases.iter().any(|a| k.eq_ignore_ascii_case(a));
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out: Vec<String> = Vec::new();
    let mut replaced = false;
    for raw in text.trim_start_matches('\u{FEFF}').lines() {
        let code = raw.trim().split([';', '#']).next().unwrap_or("").trim();
        if !code.is_empty()
            && !code.starts_with('[')
            && let Some((lhs, _)) = code.split_once('=')
            && hit(lhs.trim())
        {
            if !replaced {
                out.push(format!("{key} = {value}"));
                replaced = true;
            }
            continue;
        }
        out.push(raw.to_owned());
    }
    if !replaced {
        if out.is_empty() {
            out.push("# Mouse & Keyboard controls for ReVIve (editable live via F10 -> Controls)".to_owned());
        }
        out.push(format!("{key} = {value}"));
    }
    let mut joined = out.join(eol);
    joined.push_str(eol);
    joined
}

/// Every name that binds a key (the runtime's `binding_key_names`).
fn binding_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for c in CONTROLS {
        names.push(c.key);
        names.extend(c.aliases.iter().copied());
    }
    names.push("melee");
    names
}

/// `text` without the lines that bind a key (the runtime's `remove_ini_keys` with them).
fn remove_bindings(text: &str) -> String {
    let names = binding_names();
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let kept: Vec<&str> = text
        .trim_start_matches('\u{FEFF}')
        .lines()
        .filter(|raw| {
            let code = raw.split([';', '#']).next().unwrap_or("").trim();
            if code.is_empty() || code.starts_with('[') {
                return true;
            }
            match code.split_once('=') {
                Some((lhs, _)) => !names.iter().any(|n| lhs.trim().eq_ignore_ascii_case(n)),
                None => true,
            }
        })
        .collect();
    let mut joined = kept.join(eol);
    if !joined.is_empty() {
        joined.push_str(eol);
    }
    joined
}

// ---------------------------------------------------------------------------------------------
// Profiles and bindings.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Classic,
    Modern,
    Custom,
}

impl Profile {
    pub fn word(self) -> &'static str {
        match self {
            Profile::Classic => "classic",
            Profile::Modern => "modern",
            Profile::Custom => "custom",
        }
    }

    pub fn parse(s: &str) -> Option<Profile> {
        match s.trim().to_ascii_lowercase().as_str() {
            "classic" => Some(Profile::Classic),
            "modern" | "default" => Some(Profile::Modern),
            "custom" => Some(Profile::Custom),
            _ => None,
        }
    }
}

/// Each control's keys.
pub type Binds = BTreeMap<&'static str, Vec<String>>;

/// The keys a file's entries give each control: its own line (or an alias's), else the
/// built-in default.
pub fn resolve(e: &BTreeMap<String, String>) -> Binds {
    CONTROLS
        .iter()
        .map(|c| {
            let text = std::iter::once(c.key)
                .chain(c.aliases.iter().copied())
                .find_map(|k| e.get(k))
                .map_or(c.default, String::as_str);
            (c.key, keys_of(text))
        })
        .collect()
}

/// A preset's bindings: Classic's table, Modern's built-in defaults.
pub fn preset(p: Profile) -> Binds {
    let mut e = BTreeMap::new();
    if p == Profile::Classic {
        for &(k, v) in CLASSIC {
            e.insert(k.to_owned(), v.to_owned());
        }
    }
    resolve(&e)
}

/// The profile of a file, as the runtime's `infer_profile` reads it: Classic when it names no
/// key or binds exactly Classic's (the later additions taken as Classic's when missing),
/// Modern when it binds the defaults, else Custom.
pub fn infer(e: &BTreeMap<String, String>) -> Profile {
    let names = binding_names();
    let no_bindings = !names.iter().any(|n| e.contains_key(*n));
    let mut with_additions = e.clone();
    for &(k, v) in CLASSIC {
        if PRESET_ADDITIONS.contains(&k) && !with_additions.contains_key(k) {
            with_additions.insert(k.to_owned(), v.to_owned());
        }
    }
    let classic = no_bindings || resolve(&with_additions) == preset(Profile::Classic) || previous_classic(e);
    let named = e.get("profile").and_then(|v| Profile::parse(v));
    match named {
        Some(Profile::Classic) | None if classic => Profile::Classic,
        Some(Profile::Modern) | None if resolve(e) == preset(Profile::Modern) => Profile::Modern,
        _ => Profile::Custom,
    }
}

/// The Classic layouts of earlier releases (the runtime's `matches_previous_classic`): the
/// runtime takes such a file as Classic and brings it up to date.
fn previous_classic(e: &BTreeMap<String, String>) -> bool {
    let mut previous: BTreeMap<String, String> = CLASSIC.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect();
    previous.insert("right_stick_drag".into(), "MOUSE5".into());
    let mut old = e.clone();
    for &(k, v) in CLASSIC {
        if PRESET_ADDITIONS.contains(&k) && !old.contains_key(k) {
            old.insert(k.to_owned(), v.to_owned());
        }
    }
    if !e.contains_key("right_stick_drag") {
        old.insert("right_stick_drag".into(), "MOUSE5".into());
    }
    let actual = resolve(&old);
    if actual == resolve(&previous) {
        return true;
    }
    previous.insert("cover".into(), "Q".into());
    previous.insert("jump".into(), "MOUSE3, B".into());
    if actual == resolve(&previous) {
        return true;
    }
    // `melee` is no control of the page: these files are told apart by it only.
    previous.insert("jump".into(), "none".into());
    let melee = e.get("melee").map(|m| keys_of(m)) == Some(vec!["Mouse3".to_owned(), "B".to_owned()]);
    melee && actual == resolve(&previous)
}

/// The bindings the runtime uses for a file: a Classic file binds Classic's (the runtime fills
/// in or rewrites them at load), any other what it says.
pub fn effective(e: &BTreeMap<String, String>) -> (Profile, Binds) {
    let p = infer(e);
    match p {
        Profile::Classic => (p, preset(Profile::Classic)),
        _ => (p, resolve(e)),
    }
}

/// The new text of a file: `profile` with `binds` (a preset's bindings switch the whole file to
/// that preset, as F10 does; anything else is Custom with each changed control written), and
/// the `options` lines (`sensitivity = 1.20` and the like) set.
pub fn write(text: &str, profile: Profile, binds: &Binds, options: &[(&str, String)]) -> String {
    let e = entries(text);
    let (_, before) = effective(&e);
    let mut out = text.to_owned();
    let as_preset = matches!(profile, Profile::Classic | Profile::Modern) && *binds == preset(profile);
    if as_preset {
        out = remove_bindings(&out);
        if profile == Profile::Classic {
            for &(k, v) in CLASSIC {
                out = upsert(&out, k, &[], v);
            }
        }
        out = upsert(&out, "profile", &[], profile.word());
    } else {
        // A Classic file the runtime would have filled in: the rest of Classic written too, so
        // that marking it Custom keeps every binding it had.
        let was_preset = infer(&e) == Profile::Classic;
        for c in CONTROLS {
            let new = binds.get(c.key).cloned().unwrap_or_default();
            if was_preset || before.get(c.key) != Some(&new) {
                out = upsert(&out, c.key, c.aliases, &text_of(&new));
            }
        }
        out = upsert(&out, "profile", &[], Profile::Custom.word());
    }
    for (k, v) in options {
        let aliases: &[&str] = if *k == "sensitivity" { &["mouse_sensitivity"] } else { &[] };
        if e.get(*k).map(String::as_str) != Some(v.as_str()) {
            out = upsert(&out, k, aliases, v);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Where the file is.

/// The places the runtime reads a `controls.ini` from, in its order: `explicit` (the run's
/// `VICTORYX_CONTROLS_INI`), the ReVIve folder and its `data\<title>\`, the runtime's folder,
/// its working folder, and the title's data folder; each place once.
pub fn candidates(explicit: Option<&str>, runtime_exe: Option<&Path>, workdir: Option<&Path>, title_dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    if let Some(x) = explicit.map(str::trim).filter(|x| !x.is_empty()) {
        v.push(PathBuf::from(x));
    }
    if let Some(exe) = runtime_exe {
        if let Some(root) = exe.parent().and_then(Path::parent) {
            v.push(root.join("controls.ini"));
            v.push(root.join("data").join(crate::gamedata::TITLE_ID).join("controls.ini"));
        }
        if let Some(bin) = exe.parent() {
            v.push(bin.join("controls.ini"));
        }
    }
    if let Some(w) = workdir {
        v.push(w.join("controls.ini"));
    }
    v.push(title_dir.join("controls.ini"));
    let mut seen = std::collections::HashSet::new();
    v.retain(|p| seen.insert(p.to_string_lossy().replace('/', "\\").to_lowercase()));
    v
}

/// Where the runtime saves a new file (its `default_controls_save_path`).
pub fn save_place(explicit: Option<&str>, runtime_exe: Option<&Path>) -> Option<PathBuf> {
    if let Some(x) = explicit.map(str::trim).filter(|x| !x.is_empty()) {
        return Some(PathBuf::from(x));
    }
    let bin = runtime_exe?.parent()?;
    if bin.file_name().is_some_and(|n| n.eq_ignore_ascii_case("bin"))
        && let Some(root) = bin.parent()
    {
        return Some(root.join("controls.ini"));
    }
    Some(bin.join("controls.ini"))
}

/// A file's text, as the runtime decodes it (UTF-16 by its byte order mark, else UTF-8).
pub fn decode(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| {
        char::decode_utf16(rest.as_chunks::<2>().0.iter().map(|c| word(*c)))
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect()
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The file the runtime would read (and its text), else where it would save one (no text).
pub fn locate(cands: &[PathBuf], save: Option<PathBuf>) -> Option<(PathBuf, Option<String>)> {
    for p in cands {
        if let Ok(bytes) = std::fs::read(p) {
            return Some((p.clone(), Some(decode(&bytes))));
        }
    }
    save.map(|p| (p, None))
}

/// Writes `text` as the runtime does (a temporary file, then renamed over).
pub fn save(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("ini.new");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime_source() -> String {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtime/crates/vx-hle/src/modules/gameinput/mouse.rs");
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    /// The lines of `src` between the line starting with `from` and the next one equal to `to`.
    fn block<'a>(src: &'a str, from: &str, to: &str) -> Vec<&'a str> {
        src.lines()
            .skip_while(|l| !l.starts_with(from))
            .skip(1)
            .take_while(|l| l.trim() != to)
            .collect()
    }

    fn quoted(line: &str) -> Vec<String> {
        line.split('"').skip(1).step_by(2).map(str::to_owned).collect()
    }

    #[test]
    fn classic_preset_and_additions_are_the_runtimes() {
        let src = runtime_source();
        let theirs: Vec<(String, String)> = block(&src, "const CLASSIC_PRESET", "];")
            .iter()
            .filter(|l| l.trim_start().starts_with("(\""))
            .map(|l| {
                let q = quoted(l);
                (q[0].clone(), q[1].clone())
            })
            .collect();
        let ours: Vec<(String, String)> = CLASSIC.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(ours, theirs);
        let adds: Vec<String> = block(&src, "const PRESET_ADDITIONS", "];").iter().flat_map(|l| quoted(l)).collect();
        assert_eq!(PRESET_ADDITIONS.iter().map(|s| s.to_string()).collect::<Vec<_>>(), adds);
    }

    #[test]
    fn controls_defaults_and_aliases_are_the_runtimes() {
        let src = runtime_source();
        let table = block(&src, "pub(crate) const CONTROLS", "];");
        let mut key = String::new();
        let mut seen = 0;
        for l in table {
            let t = l.trim();
            if t.starts_with("key:") {
                key = quoted(t)[0].clone();
            } else if t.starts_with("aliases:") {
                let ours = CONTROLS.iter().find(|c| c.key == key).unwrap_or_else(|| panic!("{key} missing"));
                assert_eq!(ours.aliases.iter().map(|s| s.to_string()).collect::<Vec<_>>(), quoted(t), "{key}");
            } else if t.starts_with("default_text:") {
                let ours = CONTROLS.iter().find(|c| c.key == key).unwrap();
                assert_eq!(ours.default, quoted(t)[0], "{key}");
                seen += 1;
            }
        }
        assert_eq!(seen, CONTROLS.len() - 4, "the runtime's CONTROLS, and confirm, cancel, pause and map");
        // The extras' defaults (build_bindings' push_bind).
        for (k, d) in [("confirm", "0x0D"), ("cancel", "0x08"), ("pause", "b'P'"), ("map", "b'M'")] {
            assert!(src.contains(&format!("push_bind(&[\"{k}\"], {d},")), "{k}");
        }
    }

    #[test]
    fn every_key_name_the_runtime_reads_is_read_alike() {
        let src = runtime_source();
        let names: Vec<String> = src.lines().skip_while(|l| !l.starts_with("fn parse_vk(")).take_while(|l| !l.starts_with("fn vk_name(")).filter(|l| l.contains("=> Some(0x")).flat_map(|l| quoted(l.split("=>").next().unwrap())).map(|n| n.replace("\\\\", "\\")).collect();
        assert!(names.len() > 100);
        for n in names {
            assert!(parse_vk(&n).is_some(), "{n}");
        }
        for vk in [0x01, 0x05, 0x06, 0x20, 0x10, 0x6B, 0x60, 0x7B, b'W', b'7'] {
            assert_eq!(parse_vk(&vk_name(vk)), Some(vk));
        }
        assert_eq!(keys_of("mouse4, xbutton2 ,numpadadd"), vec!["Mouse4", "Mouse5", "NumAdd"]);
        assert_eq!(keys_of("none"), Vec::<String>::new());
    }

    const FILE: &str = "# my controls\r\nprofile = classic\r\n; a note\r\nsensitivity = 1.00\r\n";

    #[test]
    fn a_classic_file_is_classic_and_binds_every_classic_key() {
        let (p, b) = effective(&entries(FILE));
        assert_eq!(p, Profile::Classic);
        assert_eq!(b["cover"], vec!["Q", "Mouse3"]);
        assert_eq!(b["flight_fire"], vec!["Space", "Num0"]);
        assert_eq!(infer(&entries("sensitivity = 2\n")), Profile::Classic, "no binding keys");
        // Named Classic but binding one key and the defaults for the rest: the runtime says Custom.
        assert_eq!(infer(&entries("profile = classic\nmove_up = W\n")), Profile::Custom);
    }

    #[test]
    fn an_older_classic_file_is_still_classic() {
        let mut old: String = CLASSIC.iter().map(|(k, v)| format!("{k} = {v}\n")).collect();
        old = upsert(&old, "right_stick_drag", &[], "MOUSE5");
        old = upsert(&old, "cover", &[], "Q");
        old = upsert(&old, "jump", &[], "MOUSE3, B");
        assert_eq!(infer(&entries(&format!("profile = classic\n{old}"))), Profile::Classic);
        let edited = upsert(&old, "jump", &[], "J");
        assert_eq!(infer(&entries(&format!("profile = classic\n{edited}"))), Profile::Custom);
    }

    #[test]
    fn modern_is_the_runtimes_defaults() {
        let m = preset(Profile::Modern);
        assert_eq!(m["sprint"], vec!["Shift"]);
        assert_eq!(m["walk"], Vec::<String>::new());
        assert_eq!(infer(&entries("profile = modern\n")), Profile::Modern);
    }

    #[test]
    fn an_edit_keeps_comments_and_writes_two_keys_and_mouse_buttons() {
        let (_, mut b) = effective(&entries(FILE));
        b.insert("crouch", vec!["C".into(), "Mouse5".into()]);
        let out = write(FILE, Profile::Custom, &b, &[("sensitivity", "1.25".into())]);
        assert!(out.starts_with("# my controls\r\n"), "{out}");
        assert!(out.contains("; a note\r\n"));
        assert!(out.contains("crouch = C, Mouse5\r\n"));
        assert!(out.contains("profile = custom\r\n"));
        assert!(out.contains("sensitivity = 1.25\r\n"));
        assert_eq!(out.matches("move_up").count(), 1, "no line twice");
        let back = entries(&out);
        let (p, again) = effective(&back);
        assert_eq!(p, Profile::Custom);
        assert_eq!(again, b, "it reads back as written");
    }

    #[test]
    fn switching_profiles_rewrites_the_bindings_and_keeps_the_rest() {
        let custom = "# keep\nsensitivity = 2.00\nprofile = custom\nsprint = J\nlook_behind = Mouse4\n";
        let modern = write(custom, Profile::Modern, &preset(Profile::Modern), &[]);
        assert_eq!(modern, "# keep\nsensitivity = 2.00\nprofile = modern\n");
        assert_eq!(effective(&entries(&modern)).0, Profile::Modern);
        let classic = write(&modern, Profile::Classic, &preset(Profile::Classic), &[]);
        assert!(classic.starts_with("# keep\nsensitivity = 2.00\n"));
        assert_eq!(effective(&entries(&classic)), (Profile::Classic, preset(Profile::Classic)));
    }

    #[test]
    fn an_alias_line_is_replaced_by_the_key() {
        let out = upsert("A = Space\nx = B\n", "sprint", &["a"], "J");
        assert_eq!(out, "sprint = J\nx = B\n");
    }

    #[test]
    fn the_runtimes_places_in_order() {
        let exe = Path::new(r"C:\Games\ReVIve\bin\revive-runtime.exe");
        let c = candidates(Some(r"D:\c.ini"), Some(exe), Some(Path::new(r"C:\Games\ReVIve\bin")), Path::new(r"C:\Data\7952987A"));
        let s: Vec<String> = c.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(s[0], r"D:\c.ini");
        assert_eq!(s[1], r"C:\Games\ReVIve\controls.ini");
        assert!(s[2].ends_with(r"ReVIve\data\7952987A\controls.ini"));
        assert_eq!(s[3], r"C:\Games\ReVIve\bin\controls.ini");
        assert_eq!(s[4], r"C:\Data\7952987A\controls.ini");
        assert_eq!(save_place(None, Some(exe)).unwrap(), Path::new(r"C:\Games\ReVIve\controls.ini"));
        let flat = Path::new(r"C:\ReVIve\revive-runtime.exe");
        assert_eq!(save_place(None, Some(flat)).unwrap(), Path::new(r"C:\ReVIve\controls.ini"));
    }
}
