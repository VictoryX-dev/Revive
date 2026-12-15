//! Key bindings: the runtime's mouse & keyboard file (`controls.ini`, see keys_file.rs) shown and
//! edited: the profile, each control's keys, the mouse options. The mouse camera (direct or the
//! emulated stick) is no line of the file but a variable of the run, `VICTORYX_MOUSE_CAMERA`:
//! it goes through the launcher's own variables (Tools › Advanced › Test switches), as any
//! variable the launcher has no option of its own for.

use serde_json::{Map, Value, json};
use tauri::{AppHandle, State};

use super::{App, with};
use super::keys_file::{self as controls, Binds, CONTROLS, Profile};
use crate::core::Core;

/// The mouse options of the file: (key, default, kind). Kind `f2`: two decimals; `int`; `bool`.
const OPTIONS: &[(&str, f64, &str)] = &[
    ("sensitivity", 1.0, "f2"),
    ("ads_sensitivity", 1.0, "f2"),
    ("walk_scale", 0.4, "f2"),
    ("stick_drag_range", 400.0, "int"),
    ("invert_y", 0.0, "bool"),
    ("wheel_invert", 0.0, "bool"),
    ("lmb_melee", 0.0, "bool"),
    ("vehicle_auto_center", 1.0, "bool"),
    ("flight_mouse", 0.0, "bool"),
    ("keyboard_driving", 1.0, "bool"),
];

const CAMERA: &str = "VICTORYX_MOUSE_CAMERA";

fn on_off(v: &str) -> bool {
    let v = v.trim();
    v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on")
}

/// A variable as the game's run has it: the launcher's own for it, else the one the runtime
/// inherits from the launcher's environment.
fn run_var(c: &Core, name: &str) -> Option<String> {
    c.d.plan.env.get(name).cloned().or_else(|| std::env::var(name).ok())
}

/// Which file, and its text (none: there is no file yet; it is made at the first save).
fn file(c: &Core) -> Option<(std::path::PathBuf, Option<String>)> {
    let explicit = run_var(c, "VICTORYX_CONTROLS_INI");
    let runtime = c.d.facts.paths.runtime_exe.as_deref();
    let title = crate::gamedata::title_dir(&c.d.facts.paths.data_dir);
    let places = controls::candidates(explicit.as_deref(), runtime, c.d.plan.workdir.as_deref(), &title);
    controls::locate(&places, controls::save_place(explicit.as_deref(), runtime))
}

/// Direct (the runtime's default) unless the run's variable says stick.
fn camera(c: &Core) -> &'static str {
    match run_var(c, CAMERA).map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "0" | "off" | "false" | "no" | "stick" | "emulated") => "stick",
        _ => "direct",
    }
}

fn binds_json(b: &Binds) -> Value {
    Value::Object(b.iter().map(|(k, v)| ((*k).to_owned(), json!(v))).collect::<Map<_, _>>())
}

pub fn view(c: &mut Core) -> Value {
    let found = file(c);
    let text = found.as_ref().and_then(|f| f.1.clone()).unwrap_or_default();
    let e = controls::entries(&text);
    let (profile, binds) = controls::effective(&e);
    let mut options = Map::new();
    for &(k, def, kind) in OPTIONS {
        let v = e.get(k);
        let val = match kind {
            "bool" => json!(v.map_or(
                // keyboard_driving: on for a Classic file, as the runtime decides when it is missing.
                if k == "keyboard_driving" { profile == Profile::Classic } else { def != 0.0 },
                |s| if k == "vehicle_auto_center" { s.trim() != "0" && !s.eq_ignore_ascii_case("off") } else { on_off(s) }
            )),
            _ => json!(v.and_then(|s| s.trim().parse::<f64>().ok()).unwrap_or(def)),
        };
        options.insert(k.to_owned(), val);
    }
    options.insert("mouse_camera".into(), json!(camera(c)));
    json!({
        "path": found.as_ref().map(|f| f.0.display().to_string()),
        "exists": found.as_ref().is_some_and(|f| f.1.is_some()),
        "profile": profile.word(),
        "binds": binds_json(&binds),
        "presets": { "classic": binds_json(&controls::preset(Profile::Classic)), "modern": binds_json(&controls::preset(Profile::Modern)) },
        "controls": CONTROLS.iter().map(|k| json!({"id": k.key, "label": k.label, "pad": k.pad, "group": k.group})).collect::<Vec<_>>(),
        "options": options,
        "running": c.running(),
    })
}

#[tauri::command(async)]
pub fn keys_view(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, view)
}

/// The option lines to write: the ones the file has, and the ones that differ from the default.
fn option_lines(e: &std::collections::BTreeMap<String, String>, options: &Map<String, Value>) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for &(k, def, kind) in OPTIONS {
        let Some(v) = options.get(k) else { continue };
        let (text, is_default) = match kind {
            "bool" => {
                let on = v.as_bool().unwrap_or(def != 0.0);
                ((if on { "1" } else { "0" }).to_owned(), on == (def != 0.0))
            }
            "int" => {
                let n = v.as_f64().unwrap_or(def).round().clamp(50.0, 5000.0);
                (format!("{n:.0}"), n == def)
            }
            _ => {
                let (lo, hi) = match k {
                    "sensitivity" => (0.05, 10.0),
                    "walk_scale" => (0.1, 0.95),
                    _ => (0.1, 2.0),
                };
                let n = v.as_f64().unwrap_or(def).clamp(lo, hi);
                (format!("{n:.2}"), (n - def).abs() < 1e-9)
            }
        };
        let has = e.contains_key(k) || (k == "sensitivity" && e.contains_key("mouse_sensitivity"));
        if has || !is_default {
            out.push((k, text));
        }
    }
    out
}

/// The variables' text with the mouse camera set: `stick` adds the variable, `direct` (the
/// runtime's default) takes it out.
fn with_camera(text: &str, mode: &str) -> String {
    let mut t = text.to_owned();
    loop {
        let lines = crate::extra::parse(&t);
        let Some(i) = lines
            .iter()
            .rposition(|l| matches!(l, crate::extra::Line::Var { name, .. } if name.eq_ignore_ascii_case(CAMERA)))
        else {
            break;
        };
        t = crate::extra::remove(&t, i);
    }
    if mode == "stick" {
        t = crate::extra::merge(&t, &format!("{CAMERA}=stick"));
    }
    t
}

/// Save: the profile, the bindings and the options into the file the runtime reads (made where
/// the runtime would make it when there is none), the mouse camera into the run's variables.
#[tauri::command(async)]
pub fn keys_save(app: State<App>, h: AppHandle, profile: String, binds: Map<String, Value>, options: Map<String, Value>) -> Result<Value, String> {
    with(&app, &h, |c| {
        if c.running() {
            return Err("Close the game first, or change the keys in the game's F10 › Controls.".to_owned());
        }
        let (path, text) = file(c).ok_or("No runtime found: the launcher does not know where controls.ini goes.")?;
        let text = text.unwrap_or_default();
        let p = Profile::parse(&profile).ok_or("unknown profile")?;
        let mut b: Binds = Binds::new();
        for k in CONTROLS {
            let keys: Vec<String> = binds
                .get(k.key)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            b.insert(k.key, controls::keys_of(&keys.join(",")));
        }
        let e = controls::entries(&text);
        let new = controls::write(&text, p, &b, &option_lines(&e, &options));
        if new != text {
            controls::save(&path, &new).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        if let Some(mode) = options.get("mouse_camera").and_then(Value::as_str)
            && mode != camera(c)
        {
            let t = with_camera(&c.user.extra_env_text, mode);
            c.user.extra_env = crate::extra::active(&t);
            c.user.extra_env_text = t;
            c.persist();
        }
        c.say(format!("Key bindings saved to {}: they apply at the next start.", path.display()), "ok");
        Ok(view(c))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mouse_camera_variable_is_added_and_taken_out() {
        let t = with_camera("VICTORYX_HDR=1\n", "stick");
        assert_eq!(crate::extra::active(&t).get(CAMERA).map(String::as_str), Some("stick"));
        assert!(t.contains("VICTORYX_HDR=1"));
        let back = with_camera(&t, "direct");
        assert!(!crate::extra::active(&back).contains_key(CAMERA));
        assert!(back.contains("VICTORYX_HDR=1"));
    }

    #[test]
    fn options_are_written_only_when_set_or_changed() {
        let e = controls::entries("sensitivity = 1.00\n");
        let mut o = Map::new();
        o.insert("sensitivity".into(), json!(1.0));
        o.insert("ads_sensitivity".into(), json!(1.0));
        o.insert("walk_scale".into(), json!(0.6));
        o.insert("invert_y".into(), json!(true));
        let lines = option_lines(&e, &o);
        assert_eq!(
            lines,
            vec![("sensitivity", "1.00".to_owned()), ("walk_scale", "0.60".to_owned()), ("invert_y", "1".to_owned())]
        );
    }
}
