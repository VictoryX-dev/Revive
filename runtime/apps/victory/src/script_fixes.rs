//! Mission fixes: mistakes of the title's own scripts, corrected in the script's code each time
//! the title loads it. Every fix is off until asked for (`REVIVE_FIX_*`, set by the launcher's
//! Settings > Fixes & tweaks), on every card alike. Build 1.0.2.1 only.
//!
//! The title reads, decrypts, unpacks and links a script itself; the hook is the one call that
//! links it, before anything can run it. A fix is data ([`table`]): a few new bytes in place of
//! as many old ones, so it holds no memory and the script runs at its own speed. A constant that
//! counts updates can follow the frame time ([`time`]). With no fix on nothing is hooked. A script
//! that is not the one a fix was written for stays as it is. No file of the game is changed.
//!
//! Ported from `shadowdev002/EngineHook` v3.2.0 (`crates/enginehook-adapter/src/script_fixes`,
//! GPL-3.0-or-later); see `CREDITS.md`.

mod clock;
mod table;
mod time;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// A fix's key in the menu's file (the launcher writes it) and its variable.
pub(crate) const FIXES: [(&str, &str); 21] = [
    ("fix_lost_lines", "REVIVE_FIX_LOST_LINES"),
    ("fix_mission_mixups", "REVIVE_FIX_MISSION_MIXUPS"),
    ("fix_stuck_moments", "REVIVE_FIX_STUCK_MOMENTS"),
    ("fix_stunt_jumps", "REVIVE_FIX_STUNT_JUMPS"),
    ("fix_script_time", "REVIVE_FIX_SCRIPT_TIME"),
    ("fix_full_picks", "REVIVE_FIX_FULL_PICKS"),
    ("fix_minigame_controls", "REVIVE_FIX_MINIGAME_CONTROLS"),
    ("fix_hideout_talks", "REVIVE_FIX_HIDEOUT_TALKS"),
    ("fix_wanted_limit", "REVIVE_FIX_WANTED_LIMIT"),
    ("fix_unsure_timing", "REVIVE_FIX_UNSURE_TIMING"),
    ("fix_second_group", "REVIVE_FIX_SECOND_GROUP"),
    ("fix_own_dispute", "REVIVE_FIX_OWN_DISPUTE"),
    ("fix_sleep_scene", "REVIVE_FIX_SLEEP_SCENE"),
    ("fix_soft_triggers", "REVIVE_FIX_SOFT_TRIGGERS"),
    ("fix_tiring_prompt", "REVIVE_FIX_TIRING_PROMPT"),
    ("fix_tv_call", "REVIVE_FIX_TV_CALL"),
    ("fix_water_level", "REVIVE_FIX_WATER_LEVEL"),
    ("fix_third_mood", "REVIVE_FIX_THIRD_MOOD"),
    ("fix_hideout_remark", "REVIVE_FIX_HIDEOUT_REMARK"),
    ("fix_moved_furniture", "REVIVE_FIX_MOVED_FURNITURE"),
    ("fix_middle_lift", "REVIVE_FIX_MIDDLE_LIFT"),
];

/// New bytes at a place of the script's code.
struct Edit {
    at: usize,
    to: &'static [u8],
    /// The slot the new instruction reads ([`time`]).
    slot: Option<u8>,
}

/// What a fix changes in one function of one script.
struct Row {
    fix: &'static str,
    /// The program's name hash.
    script: u32,
    code_len: usize,
    function: usize,
    function_len: usize,
    /// Of the whole function as the title ships it.
    blake3: &'static str,
    edits: &'static [Edit],
}

impl Row {
    /// Whether `code` is the script this row was written for: its length, and the whole function
    /// the edits are in.
    fn fits(&self, code: &[u8]) -> bool {
        code.len() == self.code_len
            && code
                .get(self.function..self.function + self.function_len)
                .is_some_and(|f| blake3::hash(f).to_hex().as_str() == self.blake3)
    }
}

/// Writes `rows`, all of one script, into its `code`. Each is compared with the code as the title
/// loaded it, before the first write; one that does not fit writes nothing.
fn apply(rows: &[&Row], code: &mut [u8], mut told: impl FnMut(usize, bool)) {
    let fit: Vec<bool> = rows.iter().map(|row| row.fits(code)).collect();
    for (i, (row, fits)) in rows.iter().zip(fit).enumerate() {
        if fits {
            for edit in row.edits {
                code[edit.at..edit.at + edit.to.len()].copy_from_slice(edit.to);
            }
        }
        told(i, fits);
    }
}

/// The store's call of a program's constructor, `ptr(program, context)`, and the constructor.
const CONSTRUCT_CALL: usize = 0x299_4ACF;
const CONSTRUCT_CALL_CODE: [u8; 5] = [0xE8, 0xEC, 0x46, 0x47, 0x01];
const CONSTRUCT: usize = 0x3E0_91C0;
/// The program object: its name hash (u32), its code and the code's bytes (u32).
const NAME: usize = 0x10;
const CODE: usize = 0xE8;
const CODE_LEN: usize = 0xF8;

type Construct = extern "system" fn(*mut u8, usize) -> *mut u8;

struct Installed {
    construct: Construct,
    /// The rows that are on, and whether each one's outcome is in the log (a script is loaded
    /// many times).
    rows: Vec<(&'static Row, AtomicBool)>,
}

static INSTALLED: OnceLock<Installed> = OnceLock::new();

/// In place of the store's call of the program's constructor.
extern "system" fn construct(program: *mut u8, context: usize) -> *mut u8 {
    let installed = INSTALLED.get().expect("set before the call was changed");
    let made = (installed.construct)(program, context);
    // SAFETY: the program its constructor just finished; the store hands it out only after this.
    unsafe { correct(program, installed) };
    made
}

/// Applies the rows of the script `program`.
///
/// # Safety
/// `program` is a constructed program object that nothing else uses yet.
unsafe fn correct(program: *mut u8, installed: &Installed) {
    // SAFETY: by this function's contract, as the three below.
    let script = unsafe { program.add(NAME).cast::<u32>().read() };
    let (rows, told): (Vec<&Row>, Vec<&AtomicBool>) =
        installed.rows.iter().filter(|(row, _)| row.script == script).map(|(row, told)| (*row, told)).unzip();
    if rows.is_empty() {
        return;
    }
    // SAFETY: the code is one run of bytes: the interpreter goes from one instruction to the
    // next, and jumps, by adding to its address.
    let code = unsafe {
        let at = program.add(CODE).cast::<*mut u8>().read();
        if at.is_null() {
            return;
        }
        std::slice::from_raw_parts_mut(at, program.add(CODE_LEN).cast::<u32>().read() as usize)
    };
    apply(&rows, code, |i, fits| {
        let row = rows[i];
        if fits {
            row.edits.iter().filter_map(|edit| edit.slot).for_each(time::used);
        }
        if told[i].swap(true, Ordering::Relaxed) {
            return;
        }
        let script = format_args!("{script:#010x}");
        if fits {
            tracing::info!(fix = row.fix, %script, "mission fixes: applied");
        } else {
            tracing::warn!(fix = row.fix, %script, "mission fixes: the script is another version, it stays as it is");
        }
    });
}

/// Whether the image holds `code` at `at`.
///
/// # Safety
/// `base..base + size` is readable mapped memory.
unsafe fn compare(base: usize, size: usize, at: usize, code: &[u8]) -> Result<(), String> {
    if at.checked_add(code.len()).is_none_or(|end| end > size) {
        return Err(format!("title+{at:#x} is outside the image"));
    }
    // SAFETY: inside the image, checked above.
    let found = unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) };
    if found == code { Ok(()) } else { Err(format!("unexpected bytes at title+{at:#x}")) }
}

/// Whether a fix's variable asks for it.
fn asked(value: Option<&str>) -> bool {
    matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("1" | "on" | "true" | "yes"))
}

/// Puts in the fixes that are asked for. Changes nothing with none, on another build of the game
/// or where the image differs.
///
/// # Safety
/// `base..base + size` is the mapped title image and no title thread runs yet.
pub(crate) unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    let on: Vec<&str> =
        FIXES.iter().filter(|(_, var)| asked(std::env::var(var).ok().as_deref())).map(|(key, _)| *key).collect();
    if on.is_empty() {
        tracing::debug!("mission fixes: none asked for");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::warn!("mission fixes: not for this build of the game, none is in");
        return;
    }
    // SAFETY: forwarded from the caller.
    match unsafe { place(&on, base, size) } {
        Ok(places) => tracing::info!(fixes = on.join(" "), places, "mission fixes: on"),
        Err(e) => tracing::warn!("mission fixes: not all of them are in: {e}"),
    }
}

/// # Safety
/// As [`install`].
unsafe fn place(on: &[&str], base: usize, size: usize) -> Result<usize, String> {
    // SAFETY: forwarded from the caller, as all below.
    unsafe { compare(base, size, CONSTRUCT_CALL, &CONSTRUCT_CALL_CODE) }?;
    let mut rows: Vec<&'static Row> = table::ROWS.iter().filter(|row| on.contains(&row.fix)).collect();
    let timed = |row: &&Row| row.edits.iter().any(|edit| edit.slot.is_some());
    // The clock first: a row that reads a slot needs its instructions to be there.
    let clock = if rows.iter().any(timed) { unsafe { time::install(base, size) } } else { Ok(()) };
    if clock.is_err() {
        rows.retain(|row| !timed(row));
    }
    let places = rows.len();
    // SAFETY: the constructor the compared call names.
    let title = unsafe { std::mem::transmute::<usize, Construct>(base + CONSTRUCT) };
    INSTALLED
        .set(Installed { construct: title, rows: rows.into_iter().map(|row| (row, AtomicBool::new(false))).collect() })
        .map_err(|_| "already placed".to_owned())?;
    // SAFETY: the bytes just compared, a whole call; the hook has its signature and passes it on.
    unsafe { vx_loader::call_site(base + CONSTRUCT_CALL, &CONSTRUCT_CALL_CODE, construct as *const () as usize) }
        .map_err(|e| format!("the scripts' constructor at title+{CONSTRUCT_CALL:#x}: {e}"))?;
    clock.map(|()| places).map_err(|e| format!("the steady timing is left out, {e}"))
}

#[cfg(test)]
mod tests {
    use super::clock::{Clock, Rule};
    use super::*;

    #[test]
    fn every_fix_has_rows_and_every_row_a_fix() {
        for (key, var) in FIXES {
            assert_eq!(var, format!("REVIVE_{}", key.to_ascii_uppercase()));
            assert!(table::ROWS.iter().any(|row| row.fix == key), "{key}");
        }
        assert!(table::ROWS.iter().all(|row| FIXES.iter().any(|(key, _)| *key == row.fix)));
    }

    /// The edits lie in their functions, no two of one script meet (so the fixes do not depend on
    /// each other), and an edit names a slot exactly when it is one of our two instructions, with
    /// one operand byte to a slot.
    #[test]
    fn the_rows_are_whole() {
        let mut places = Vec::new();
        let mut pairs = Vec::new();
        for row in table::ROWS {
            assert!(!row.edits.is_empty() && row.function + row.function_len <= row.code_len, "{:#x}", row.script);
            assert_eq!(row.blake3.len(), 64);
            for edit in row.edits {
                let end = edit.at + edit.to.len();
                assert!(!edit.to.is_empty() && edit.at >= row.function && end <= row.function + row.function_len);
                let ours = (edit.to.len() == 3 && edit.to.starts_with(&[0xE8, 0x5E]))
                    || (edit.to.len() == 6 && edit.to.starts_with(&[0xEF, 0x4D]));
                assert_eq!(edit.slot.is_some(), ours, "{:#x} {:#x}", row.script, edit.at);
                places.push((row.script, edit.at, end));
                pairs.extend(edit.slot.map(|slot| (slot, edit.to[2])));
            }
        }
        places.sort_unstable();
        assert!(places.windows(2).all(|w| w[0].0 != w[1].0 || w[0].2 <= w[1].1));
        pairs.sort_unstable();
        pairs.dedup();
        let numbers: Vec<u8> = pairs.iter().map(|(slot, _)| *slot).collect();
        assert_eq!(numbers, table::SLOTS.iter().map(|slot| slot.number).collect::<Vec<_>>());
        assert!(table::SLOTS.iter().all(|slot| slot.rule.admits(slot.constant)));
    }

    #[test]
    fn a_row_changes_only_the_script_it_was_written_for() {
        const EDITS: &[Edit] = &[Edit { at: 5, to: &[9, 9], slot: None }];
        let code: Vec<u8> = (0..16).collect();
        let hash: &'static str = Box::leak(blake3::hash(&code[4..12]).to_hex().to_string().into_boxed_str());
        let row = Row { fix: "x", script: 1, code_len: 16, function: 4, function_len: 8, blake3: hash, edits: EDITS };
        let run = |code: &mut [u8]| {
            let mut out = Vec::new();
            apply(&[&row], code, |_, fits| out.push(fits));
            out
        };
        let mut right = code.clone();
        assert_eq!(run(&mut right), [true]);
        assert_eq!(right, [0, 1, 2, 3, 4, 9, 9, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        // Loaded again from a copy already changed, another function, another length: untouched.
        for mut other in [right.clone(), { let mut c = code.clone(); c[11] = 0; c }, code[..15].to_vec()] {
            let before = other.clone();
            assert_eq!(run(&mut other), [false]);
            assert_eq!(other, before);
        }
    }

    #[test]
    fn a_fix_is_off_until_asked_for() {
        assert!([None, Some(""), Some("0"), Some("off"), Some("2")].into_iter().all(|v| !asked(v)));
        assert!(["1", " On ", "true", "yes"].into_iter().all(|v| asked(Some(v))));
    }

    #[test]
    fn a_wait_lasts_as_long_at_any_frame_rate() {
        for (fps, count) in [(30.0f32, 30), (60.0, 60), (120.0, 120)] {
            let mut clock = Clock::new();
            (0..2000).for_each(|_| clock.add(1.0 / fps));
            assert!(Rule::Count.bits(30.0, 0, &clock).abs_diff(count) <= 1, "{fps}");
            let step = f32::from_bits(Rule::Step.bits(0.3, 0, &clock));
            assert!((step * fps - 9.0).abs() < 0.01, "{fps}: {step}");
            let share = f32::from_bits(Rule::Share.bits(0.1, 0, &clock));
            assert!(((1.0 - share).powf(fps / 30.0) - 0.9).abs() < 0.001, "{fps}: {share}");
        }
        // At the console's rate: the script's own constant, bit for bit.
        let clock = Clock::new();
        for slot in table::SLOTS {
            let plain = slot.rule.plain(slot.constant);
            assert_eq!(slot.rule.bits(slot.constant, plain, &clock), plain, "{}", slot.number);
        }
    }

    #[test]
    fn places_outside_the_image_are_refused() {
        let image = [1u8, 2, 3, 4];
        let base = image.as_ptr() as usize;
        // SAFETY: the array above.
        unsafe {
            assert!(compare(base, 4, 1, &[2, 3]).is_ok());
            assert!(compare(base, 4, 1, &[2, 4]).is_err());
            assert!(compare(base, 4, 3, &[4, 5]).is_err());
            assert!(compare(base, 4, usize::MAX, &[1]).is_err());
        }
    }
}
