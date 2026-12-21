//! Scripted gamepad input, `VICTORYX_INPUT_SCRIPT=<path>`: timed steps that
//! press host pad slot 0's buttons, sticks and triggers, for runs nobody
//! plays. Slot 0 is then always connected: the script's state on top of the
//! host pad there (buttons added, a stick or trigger the script sets taking
//! its value), or the script's alone with none there. The steps run in the
//! poll thread, so a reading is made per change of the merged state.
//!
//! One step a line, `#` starts a comment:
//!
//! ```text
//! <when> <what>
//! <when>: <seconds>s since the process started | f<frame> (frames begun)
//! <what>: press <button> [<ms>]   down, held <ms> (150), up
//!         down <button> | up <button>
//!         stick <l|r> <x> <y>     -1 to 1, up positive; held until the
//!                                 next; 0 0 hands it back to the host
//!         trigger <l|r> <v>       0 to 1; 0 hands it back to the host
//! ```
//!
//! Buttons: A, B, X, Y, MENU, VIEW, UP, DOWN, LEFT, RIGHT, LEFT_SHOULDER,
//! RIGHT_SHOULDER, LEFT_STICK, RIGHT_STICK (any case). Each step happens
//! once, at the first poll at or after its moment; steps due at the same
//! poll happen in file order. A bad line refuses the whole script.

use std::fmt;
use std::time::{Duration, Instant};

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, Source, UP, VIEW, X, Y,
};

const BUTTONS: [(&str, u32); 14] = [
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("MENU", MENU),
    ("VIEW", VIEW),
    ("UP", UP),
    ("DOWN", DOWN),
    ("LEFT", LEFT),
    ("RIGHT", RIGHT),
    ("LEFT_SHOULDER", LEFT_SHOULDER),
    ("RIGHT_SHOULDER", RIGHT_SHOULDER),
    ("LEFT_STICK", LEFT_STICK),
    ("RIGHT_STICK", RIGHT_STICK),
];

const PRESS: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    Seconds(Duration),
    Frame(u64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    Press(u32, Duration),
    Down(u32),
    Up(u32),
    /// Left (0) or right (1), x, y.
    Stick(usize, f32, f32),
    Trigger(usize, f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Step {
    when: When,
    what: What,
}

fn button_name(bit: u32) -> &'static str {
    BUTTONS.iter().find(|b| b.1 == bit).map_or("?", |b| b.0)
}

fn side_name(side: usize) -> &'static str {
    if side == 0 { "l" } else { "r" }
}

impl fmt::Display for What {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            What::Press(b, held) => write!(f, "press {} {} ms", button_name(b), held.as_millis()),
            What::Down(b) => write!(f, "down {}", button_name(b)),
            What::Up(b) => write!(f, "up {}", button_name(b)),
            What::Stick(s, x, y) => write!(f, "stick {} {x} {y}", side_name(s)),
            What::Trigger(s, v) => write!(f, "trigger {} {v}", side_name(s)),
        }
    }
}

fn when(word: &str) -> Result<When, String> {
    if let Some(frame) = word.strip_prefix('f') {
        frame
            .parse()
            .map(When::Frame)
            .map_err(|_| format!("bad frame `{word}`"))
    } else if let Some(seconds) = word.strip_suffix('s') {
        seconds
            .parse::<f64>()
            .ok()
            .filter(|s| *s >= 0.0)
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
            .map(When::Seconds)
            .ok_or_else(|| format!("bad time `{word}`"))
    } else {
        Err(format!("`{word}` is no time (`<seconds>s` or `f<frame>`)"))
    }
}

fn button(word: &str) -> Result<u32, String> {
    BUTTONS
        .iter()
        .find(|b| b.0.eq_ignore_ascii_case(word))
        .map(|b| b.1)
        .ok_or_else(|| format!("unknown button `{word}`"))
}

fn side(word: &str) -> Result<usize, String> {
    match word {
        "l" | "L" => Ok(0),
        "r" | "R" => Ok(1),
        _ => Err(format!("`{word}` is neither l nor r")),
    }
}

fn level(word: &str, low: f32) -> Result<f32, String> {
    word.parse::<f32>()
        .ok()
        .filter(|v| (low..=1.0).contains(v))
        .ok_or_else(|| format!("`{word}` is not a number from {low} to 1"))
}

fn what(words: &[&str]) -> Result<What, String> {
    Ok(match words {
        ["press", b] => What::Press(button(b)?, PRESS),
        ["press", b, ms] => {
            let ms = ms
                .parse::<u64>()
                .ok()
                .filter(|&ms| ms > 0)
                .ok_or_else(|| format!("`{ms}` is no hold in milliseconds"))?;
            What::Press(button(b)?, Duration::from_millis(ms))
        }
        ["down", b] => What::Down(button(b)?),
        ["up", b] => What::Up(button(b)?),
        ["stick", s, x, y] => What::Stick(side(s)?, level(x, -1.0)?, level(y, -1.0)?),
        ["trigger", s, v] => What::Trigger(side(s)?, level(v, 0.0)?),
        _ => return Err("not a step (press, down, up, stick, trigger)".into()),
    })
}

/// The steps of a script, or the first bad line (from 1) and what is wrong.
/// A UTF-8 byte order mark before the first line is skipped.
fn parse(text: &str) -> Result<Vec<Step>, (usize, String)> {
    let mut steps = Vec::new();
    for (i, line) in text.trim_start_matches('\u{FEFF}').lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default();
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some((first, rest)) = words.split_first() else {
            continue;
        };
        let step = when(first).and_then(|when| what(rest).map(|what| Step { when, what }));
        steps.push(step.map_err(|e| (i + 1, e))?);
    }
    Ok(steps)
}

#[cfg(test)]
mod parse_tests {
    use super::{
        A, B, LEFT_SHOULDER, LEFT_STICK, MENU, PRESS, RIGHT_SHOULDER, Step, What, When, X, Y,
        button, button_name, level, parse, side, side_name, what, when,
    };
    use std::time::Duration;

    /// PowerShell 5's `-Encoding UTF8` and Notepad's "UTF-8 with BOM" start the file
    /// with a byte order mark; the first step is still read.
    #[test]
    fn a_byte_order_mark_does_not_refuse_the_script() {
        let steps = parse("\u{FEFF}1s press X\r\nf10 down X\r\n").expect("the script is read");
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].when, When::Seconds(Duration::from_secs(1)));
        assert_eq!(steps[0].what, What::Press(X, Duration::from_millis(150)));
        assert_eq!(steps[1].when, When::Frame(10));
        // A bad line is still named by its number.
        assert_eq!(parse("\u{FEFF}1s press X\nnope\n").unwrap_err().0, 2);
    }

    #[test]
    fn times_and_frames_parse_and_report_what_is_wrong() {
        assert_eq!(when("0s"), Ok(When::Seconds(Duration::ZERO)));
        assert_eq!(when("1s"), Ok(When::Seconds(Duration::from_secs(1))));
        assert_eq!(when("0.25s"), Ok(When::Seconds(Duration::from_millis(250))));
        assert_eq!(when("f0"), Ok(When::Frame(0)));
        assert_eq!(when("f10"), Ok(When::Frame(10)));
        assert_eq!(when("fs"), Err("bad frame `fs`".to_owned()));
        assert_eq!(when("f-1"), Err("bad frame `f-1`".to_owned()));
        assert_eq!(when("-1s"), Err("bad time `-1s`".to_owned()));
        assert_eq!(when("s"), Err("bad time `s`".to_owned()));
        assert_eq!(when("NaNs"), Err("bad time `NaNs`".to_owned()));
        assert_eq!(when("infs"), Err("bad time `infs`".to_owned()));
        assert_eq!(when("1e300s"), Err("bad time `1e300s`".to_owned()));
        assert_eq!(
            when("1"),
            Err("`1` is no time (`<seconds>s` or `f<frame>`)".to_owned())
        );
        assert_eq!(
            when("1m"),
            Err("`1m` is no time (`<seconds>s` or `f<frame>`)".to_owned())
        );
    }

    #[test]
    fn buttons_sides_and_levels_are_case_insensitive_and_bounded() {
        assert_eq!(button("a"), Ok(A));
        assert_eq!(button("A"), Ok(A));
        assert_eq!(button("Left_Shoulder"), Ok(LEFT_SHOULDER));
        assert_eq!(button("menu"), Ok(MENU));
        assert_eq!(button("Q"), Err("unknown button `Q`".to_owned()));
        assert_eq!(side("l"), Ok(0));
        assert_eq!(side("L"), Ok(0));
        assert_eq!(side("r"), Ok(1));
        assert_eq!(side("R"), Ok(1));
        assert_eq!(side("x"), Err("`x` is neither l nor r".to_owned()));
        assert_eq!(level("-1", -1.0), Ok(-1.0));
        assert_eq!(level("1", -1.0), Ok(1.0));
        assert_eq!(level("0.5", 0.0), Ok(0.5));
        assert_eq!(level("0", 0.0), Ok(0.0));
        assert_eq!(
            level("-0.01", 0.0),
            Err("`-0.01` is not a number from 0 to 1".to_owned())
        );
        assert_eq!(
            level("1.01", -1.0),
            Err("`1.01` is not a number from -1 to 1".to_owned())
        );
        assert_eq!(
            level("x", -1.0),
            Err("`x` is not a number from -1 to 1".to_owned())
        );
        assert_eq!(
            level("NaN", -1.0),
            Err("`NaN` is not a number from -1 to 1".to_owned())
        );
    }

    #[test]
    fn what_parses_every_step_form_and_refuses_the_rest() {
        assert_eq!(what(&["press", "A"]), Ok(What::Press(A, PRESS)));
        assert_eq!(
            what(&["press", "b", "200"]),
            Ok(What::Press(B, Duration::from_millis(200)))
        );
        assert_eq!(what(&["down", "X"]), Ok(What::Down(X)));
        assert_eq!(what(&["up", "X"]), Ok(What::Up(X)));
        assert_eq!(
            what(&["stick", "l", "0.5", "-1"]),
            Ok(What::Stick(0, 0.5, -1.0))
        );
        assert_eq!(
            what(&["stick", "R", "0", "0"]),
            Ok(What::Stick(1, 0.0, 0.0))
        );
        assert_eq!(what(&["trigger", "l", "1"]), Ok(What::Trigger(0, 1.0)));
        assert_eq!(what(&["trigger", "r", "0"]), Ok(What::Trigger(1, 0.0)));
        assert_eq!(
            what(&["press", "A", "0"]),
            Err("`0` is no hold in milliseconds".to_owned())
        );
        assert_eq!(
            what(&["press", "A", "x"]),
            Err("`x` is no hold in milliseconds".to_owned())
        );
        assert_eq!(what(&["press", "Q"]), Err("unknown button `Q`".to_owned()));
        let not_a_step = "not a step (press, down, up, stick, trigger)".to_owned();
        assert_eq!(what(&["press"]), Err(not_a_step.clone()));
        assert_eq!(what(&["press", "A", "1", "2"]), Err(not_a_step.clone()));
        assert_eq!(what(&["jump", "A"]), Err(not_a_step.clone()));
        assert_eq!(what(&["stick", "l", "0.5"]), Err(not_a_step.clone()));
        assert_eq!(what(&["trigger", "l"]), Err(not_a_step));
    }

    #[test]
    fn parse_skips_comments_and_names_the_bad_line() {
        let steps = parse("# head\n\n1s press A # note\n   \nf2 stick r 0.5 0.5\n").unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(
            steps[0],
            Step {
                when: When::Seconds(Duration::from_secs(1)),
                what: What::Press(A, PRESS),
            }
        );
        assert_eq!(
            steps[1],
            Step {
                when: When::Frame(2),
                what: What::Stick(1, 0.5, 0.5)
            }
        );
        assert!(parse("").unwrap().is_empty());
        assert!(parse("# only a comment\n\n").unwrap().is_empty());
        assert!(parse("#\n").unwrap().is_empty());
        assert_eq!(
            parse("1s press A\n2s jump A\n"),
            Err((2, "not a step (press, down, up, stick, trigger)".to_owned()))
        );
        assert_eq!(
            parse("nope press A\n"),
            Err((
                1,
                "`nope` is no time (`<seconds>s` or `f<frame>`)".to_owned()
            ))
        );
        assert_eq!(
            parse("1s press A\n2s press Q\n"),
            Err((2, "unknown button `Q`".to_owned()))
        );
        // A bad time is reported before a bad step on the same line.
        assert_eq!(
            parse("x jump A\n"),
            Err((1, "`x` is no time (`<seconds>s` or `f<frame>`)".to_owned()))
        );
        // A comment after a bare time leaves no step.
        assert_eq!(
            parse("1s # just a time\n"),
            Err((1, "not a step (press, down, up, stick, trigger)".to_owned()))
        );
    }

    #[test]
    fn steps_display_back_as_the_script_spells_them() {
        assert_eq!(
            What::Press(X, Duration::from_millis(150)).to_string(),
            "press X 150 ms"
        );
        assert_eq!(
            What::Press(A, Duration::from_millis(1000)).to_string(),
            "press A 1000 ms"
        );
        assert_eq!(
            What::Down(RIGHT_SHOULDER).to_string(),
            "down RIGHT_SHOULDER"
        );
        assert_eq!(What::Up(LEFT_STICK).to_string(), "up LEFT_STICK");
        assert_eq!(What::Stick(0, 0.5, -1.0).to_string(), "stick l 0.5 -1");
        assert_eq!(What::Stick(1, 0.25, 0.75).to_string(), "stick r 0.25 0.75");
        assert_eq!(What::Trigger(0, 1.0).to_string(), "trigger l 1");
        assert_eq!(What::Trigger(1, 0.5).to_string(), "trigger r 0.5");
        assert_eq!(What::Down(0x4000).to_string(), "down ?");
        assert_eq!(What::Press(0x4000, PRESS).to_string(), "press ? 150 ms");
        assert_eq!(button_name(MENU), "MENU");
        assert_eq!(button_name(0), "?");
        assert_eq!(side_name(0), "l");
        assert_eq!(side_name(1), "r");
        assert_eq!(side_name(2), "r");
    }
}

/// The host's input with the script's pad on host slot 0.
struct Scripted {
    host: Box<dyn Source>,
    started: Instant,
    /// Steps still to happen, in file order.
    pending: Vec<Step>,
    buttons: u32,
    /// A press's release: when, and the button.
    releases: Vec<(Instant, u32)>,
    sticks: [Option<(f32, f32)>; 2],
    triggers: [Option<f32>; 2],
}

impl Scripted {
    /// Brings the script up to now: releases first, so a press made in this
    /// poll is seen down by at least one reading.
    fn advance(&mut self) {
        let now = Instant::now();
        let buttons = &mut self.buttons;
        self.releases.retain(|&(at, bit)| {
            let due = at <= now;
            if due {
                *buttons &= !bit;
            }
            !due
        });
        if self.pending.is_empty() {
            return;
        }
        let elapsed = now.saturating_duration_since(self.started);
        let frame = vx_gpu::frame::current();
        let due = |s: &Step| match s.when {
            When::Seconds(at) => elapsed >= at,
            When::Frame(at) => frame >= at,
        };
        let (due, left): (Vec<Step>, Vec<Step>) =
            std::mem::take(&mut self.pending).into_iter().partition(due);
        self.pending = left;
        for step in due {
            tracing::debug!(
                "input script: frame {frame}, {:.1} s: {}",
                elapsed.as_secs_f64(),
                step.what
            );
            // A button's latest step decides when it goes up: a release an
            // earlier press left pending is dropped.
            match step.what {
                What::Press(bit, held) => {
                    self.buttons |= bit;
                    self.releases.retain(|&(_, b)| b != bit);
                    self.releases.push((now + held, bit));
                }
                What::Down(bit) => {
                    self.buttons |= bit;
                    self.releases.retain(|&(_, b)| b != bit);
                }
                What::Up(bit) => {
                    self.buttons &= !bit;
                    self.releases.retain(|&(_, b)| b != bit);
                }
                What::Stick(s, x, y) => self.sticks[s] = (x != 0.0 || y != 0.0).then_some((x, y)),
                What::Trigger(s, v) => self.triggers[s] = (v != 0.0).then_some(v),
            }
        }
    }

    /// The host pad with the script's state on top.
    fn over(&self, pad: PadState) -> PadState {
        let [(left_x, left_y), (right_x, right_y)] = [
            self.sticks[0].unwrap_or((pad.left_x, pad.left_y)),
            self.sticks[1].unwrap_or((pad.right_x, pad.right_y)),
        ];
        PadState {
            buttons: pad.buttons | self.buttons,
            left_trigger: self.triggers[0].unwrap_or(pad.left_trigger),
            right_trigger: self.triggers[1].unwrap_or(pad.right_trigger),
            left_x,
            left_y,
            right_x,
            right_y,
        }
    }
}

impl Source for Scripted {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        let host = self.host.pad(slot);
        if slot != 0 {
            return host;
        }
        self.advance();
        Some(self.over(host.unwrap_or_default()))
    }
    fn keys(&mut self) -> Vec<super::KeyState> {
        self.host.keys()
    }
    fn rumbler(&self) -> super::Rumbler {
        self.host.rumbler()
    }
}

/// When the process was created; the script's seconds count from it.
fn process_start() -> Instant {
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own process and four valid out pointers.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    let now = Instant::now();
    // FILETIME: 100 ns units since 1601, 11,644,473,600 s before 1970.
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let created = Duration::from_nanos(created.saturating_mul(100));
    let since_1601 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        + Duration::from_secs(11_644_473_600);
    let start = since_1601
        .checked_sub(created)
        .filter(|_| ok != 0 && created != Duration::ZERO)
        .and_then(|age| now.checked_sub(age));
    match start {
        Some(start) => start,
        None => {
            tracing::warn!("input script: no process start time; seconds count from now");
            now
        }
    }
}

/// The host's input, with the script `VICTORYX_INPUT_SCRIPT` names played on
/// slot 0; the host's alone when it is unset, unreadable or has a bad line.
pub(super) fn wrap(host: Box<dyn Source>) -> Box<dyn Source> {
    let Some(path) = std::env::var_os("VICTORYX_INPUT_SCRIPT").filter(|p| !p.is_empty()) else {
        return host;
    };
    let path = std::path::PathBuf::from(path);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => {
            tracing::warn!(path = %path.display(), %e, "input script: not read, none is played");
            return host;
        }
    };
    match parse(&text) {
        Ok(steps) => {
            let started = process_start();
            tracing::info!(
                path = %path.display(),
                steps = steps.len(),
                process_age_s = format_args!("{:.1}", started.elapsed().as_secs_f64()),
                "input script: played on pad slot 0, which is connected from now on"
            );
            Box::new(Scripted {
                host,
                started,
                pending: steps,
                buttons: 0,
                releases: Vec::new(),
                sticks: [None; 2],
                triggers: [None; 2],
            })
        }
        Err((line, e)) => {
            tracing::warn!(path = %path.display(), line, "input script: refused, none is played: {e}");
            host
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoPad;

    impl Source for NoPad {
        fn pad(&mut self, _: usize) -> Option<PadState> {
            None
        }
        fn keys(&mut self) -> Vec<super::super::KeyState> {
            Vec::new()
        }
        fn rumbler(&self) -> super::super::Rumbler {
            Box::new(|_, _, _| {})
        }
    }

    fn scripted(text: &str) -> Scripted {
        Scripted {
            host: Box::new(NoPad),
            started: Instant::now(),
            pending: parse(text).unwrap(),
            buttons: 0,
            releases: Vec::new(),
            sticks: [None; 2],
            triggers: [None; 2],
        }
    }

    #[test]
    fn a_held_button_outlasts_an_earlier_press_of_it() {
        // `down` holds the button until an `up`: the release a `press` of the
        // same button left pending must not let it go.
        let mut s = scripted("0s press A 1\n0s down A\n");
        s.advance();
        std::thread::sleep(Duration::from_millis(20));
        s.advance();
        assert_eq!(s.buttons & A, A);

        // A second press holds the button for its own time from when it is made.
        let mut s = scripted("0s press B 1\n0s press B 10000\n");
        s.advance();
        std::thread::sleep(Duration::from_millis(20));
        s.advance();
        assert_eq!(s.buttons & B, B);
    }

    #[test]
    fn over_lays_the_script_state_on_the_host_pad() {
        let mut s = scripted("0s down A\n0s stick l 0.5 -0.25\n0s trigger r 0.8\n");
        s.advance();
        let host = PadState {
            buttons: B,
            left_trigger: 0.1,
            right_trigger: 0.2,
            left_x: 0.9,
            left_y: 0.9,
            right_x: 0.3,
            right_y: 0.4,
        };
        let merged = s.over(host);
        assert_eq!(merged.buttons, A | B);
        assert_eq!((merged.left_x, merged.left_y), (0.5, -0.25));
        assert_eq!((merged.right_x, merged.right_y), (0.3, 0.4));
        assert_eq!(merged.left_trigger, 0.1);
        assert_eq!(merged.right_trigger, 0.8);

        // `0 0` and `0` hand a stick and a trigger back to the host.
        let mut s =
            scripted("0s stick l 0.5 0.5\n0s stick l 0 0\n0s trigger r 1\n0s trigger r 0\n");
        s.advance();
        assert_eq!(s.over(host), host);
    }

    #[test]
    fn only_slot_zero_carries_the_script_and_an_empty_host_pad_still_answers() {
        let mut s = scripted("0s down A\n9999s down B\n");
        assert_eq!(s.pad(1), None);
        assert_eq!(
            s.pending.len(),
            2,
            "another slot does not advance the script"
        );
        let zero = s.pad(0).expect("slot 0 is always connected");
        assert_eq!(
            zero,
            PadState {
                buttons: A,
                ..PadState::default()
            }
        );
        assert_eq!(s.pending.len(), 1);
        assert!(s.keys().is_empty());
        let _ = s.rumbler();
    }

    #[test]
    fn due_steps_apply_in_file_order_and_undue_ones_wait() {
        let mut s = scripted("0s down A\n0s up A\n0s down B\n9999s down X\n");
        s.advance();
        assert_eq!(s.buttons, B);
        assert_eq!(s.pending.len(), 1);
        assert_eq!(s.pending[0].what, What::Down(X));

        // Frames: f0 is due at once, a frame far ahead waits.
        let mut s = scripted("f0 down Y\nf999999999 down X\n");
        s.advance();
        assert_eq!(s.buttons, Y);
        assert_eq!(s.pending.len(), 1);

        // A press releases when its hold is over.
        let mut s = scripted("0s press A 1\n");
        s.advance();
        assert_eq!(s.buttons, A);
        std::thread::sleep(Duration::from_millis(20));
        s.advance();
        assert_eq!(s.buttons, 0);

        // `up` clears the button and drops the release a press left pending.
        let mut s = scripted("0s press A 5\n0s up A\n");
        s.advance();
        std::thread::sleep(Duration::from_millis(20));
        s.advance();
        assert_eq!(s.buttons, 0);
        assert!(s.releases.is_empty());

        // Sticks and triggers set and clear.
        let mut s = scripted("0s stick l 0.5 -0.5\n0s trigger r 1\n");
        s.advance();
        assert_eq!(s.sticks[0], Some((0.5, -0.5)));
        assert_eq!(s.triggers[1], Some(1.0));
        let mut s = scripted("0s stick l 0 0\n0s trigger r 0\n");
        s.advance();
        assert_eq!(s.sticks[0], None);
        assert_eq!(s.triggers[1], None);
    }
}
