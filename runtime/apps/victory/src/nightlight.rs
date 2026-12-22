//! Night window & globe streetlamp hook for retail Xbox Series 1.0.2.1.
//! Samples the game clock inside `update_dynamic` to feed `USER_WINDOW_NIGHT`
//! and supplemental static globe lights without replacing the title's weather
//! system. Ported from `crsN/crsn-nightlight-fix` (GPL-3.0-or-later).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

#[path = "globes.rs"]
mod globes;

const RETAIL_1021_BLAKE3: &str =
    "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const UPDATE_DYNAMIC_RVA: usize = 0x237_0F50;
const UPDATE_DYNAMIC_ENTRY: &[u8] = &[0x56, 0x48, 0x83, 0xEC, 0x50];
const CLOCK_RVA: usize = 0xAB5_CDC0;

static BASE: OnceLock<usize> = OnceLock::new();
static ORIG_UPDATE_DYNAMIC: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DateTime {
    weekday: i32,
    day: i32,    // 1..=31
    month: i32,  // 0..=11
    year: i32,   // >= 1970
    hour: i32,   // 0..=23
    minute: i32, // 0..=59
    second: i32, // 0..=59
    ms: i32,     // 0..=999
}

#[inline]
unsafe fn get<T: Copy>(addr: usize) -> T {
    unsafe { (addr as *const T).read_unaligned() }
}

#[inline]
unsafe fn put<T>(addr: usize, value: T) {
    unsafe { (addr as *mut T).write_unaligned(value) }
}

fn env_enabled() -> bool {
    !std::env::var("VICTORYX_NIGHT_LIGHTING").is_ok_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

fn time_of_day_fraction(dt: &DateTime) -> f32 {
    let h = dt.hour as f32
        + dt.minute as f32 / 60.0
        + dt.second as f32 / 3600.0
        + dt.ms as f32 / 3_600_000.0;
    h / 24.0
}

fn clock_is_valid(c: &DateTime) -> bool {
    (1970..2600).contains(&c.year)
        && (0..12).contains(&c.month)
        && (1..=31).contains(&c.day)
        && (0..24).contains(&c.hour)
        && (0..60).contains(&c.minute)
        && (0..60).contains(&c.second)
}

// Noon-to-noon calendar index. Before noon use the previous civil day, including
// on 1 January and across leap days. The title uses zero-based months.
fn window_night(c: &DateTime) -> u32 {
    const START: [i32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let y = c.year - 1;
    let leap = c.year % 4 == 0 && (c.year % 100 != 0 || c.year % 400 == 0);
    let date = 365 * y + y / 4 - y / 100 + y / 400 + START[c.month as usize]
        + i32::from(leap && c.month >= 2) + c.day;
    (date - i32::from(c.hour < 12)) as u32
}

// Carry the blend and the date in one atomic word, so a draw cannot see a
// new date with the previous evening's blend. Use native distant colours by day.
fn window_state(c: &DateTime) -> u32 {
    let hours_from_noon = (time_of_day_fraction(c) * 24.0 - 12.0).abs();
    let t = ((hours_from_noon - 5.0) / 2.0).clamp(0.0, 1.0);
    let fade = (t * t * (3.0 - 2.0 * t) * 255.0).round() as u32;
    window_night(c) | (fade << 24)
}

// Time-only hour buttons can wrap time without advancing the calendar.
// Count only those missing midnights.
#[derive(Default)]
struct WindowClock {
    previous: Option<(u32, i32)>,
    offset: i32,
}

impl WindowClock {
    fn sample(&mut self, clock: &DateTime) -> u32 {
        let state = window_state(clock);
        let night = state & 0x00ff_ffff;
        let day = night + u32::from(clock.hour < 12);
        if let Some((prev, hour)) = self.previous.replace((day, clock.hour)) {
            if day == prev {
                if hour >= 18 && clock.hour < 6 {
                    self.offset = self.offset.wrapping_add(1);
                } else if hour < 6 && clock.hour >= 18 {
                    self.offset = self.offset.wrapping_sub(1);
                }
            } else if day.abs_diff(prev) > 1 {
                self.offset = 0;
            }
        }
        (state & 0xff00_0000) | (night.wrapping_add_signed(self.offset) & 0x00ff_ffff)
    }
}

// 1.0.2.1 model lookup used by IS_MODEL_VALID. Run on the game thread
// before streaming builds the post and its light child.
unsafe fn refresh_globe(base: usize) {
    const GLOBE: u64 = 0x0029_240b_6bd0_d6a0;
    unsafe {
        let lookup: extern "system" fn(u64, *mut u32, u32) -> usize =
            std::mem::transmute(base + 0x00bf810);
        let mut index = 0x3f_ffff;
        let model = lookup(GLOBE, &mut index, 0);
        if model != 0
            && get::<u64>(model + 0x60) == GLOBE
            && get::<u32>(model + 0x48) == 0x409a_e3fc
            && get::<f32>(model + 0x3c) == 60.0
        {
            put(model + 0x3c, 32.0_f32);
            tracing::info!("lighting: using the close globe model inside the stable near range");
        }
    }
}

extern "system" fn hook_update_dynamic() {
    let Some(&base) = BASE.get() else {
        return;
    };
    unsafe { refresh_globe(base) };
    let orig: extern "system" fn() =
        unsafe { std::mem::transmute(ORIG_UPDATE_DYNAMIC.load(Ordering::Acquire)) };
    orig();
    unsafe {
        let clk = get::<DateTime>(base + CLOCK_RVA);
        if !clock_is_valid(&clk) {
            return;
        }
        static CLOCK: Mutex<WindowClock> = Mutex::new(WindowClock {
            previous: None,
            offset: 0,
        });
        let sample = CLOCK.lock().unwrap_or_else(|e| e.into_inner()).sample(&clk);
        vx_gpu::set_window_night(sample);
        globes::draw(base, sample >> 24);
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub fn install(blake3_hex: &str, base: usize) {
    if !env_enabled() {
        tracing::info!("night lighting: disabled (VICTORYX_NIGHT_LIGHTING=0)");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_1021_BLAKE3) {
        tracing::debug!("night lighting: unsupported build hash; globe/clock hook left out");
        return;
    }
    // SAFETY: image is mapped at `base` and no title code runs yet.
    let got = unsafe {
        core::slice::from_raw_parts((base + UPDATE_DYNAMIC_RVA) as *const u8, UPDATE_DYNAMIC_ENTRY.len())
    };
    if got != UPDATE_DYNAMIC_ENTRY {
        tracing::warn!(
            rva = format_args!("{UPDATE_DYNAMIC_RVA:#x}"),
            "night lighting: update_dynamic prologue mismatch; hook left out"
        );
        return;
    }
    let _ = BASE.set(base);
    match unsafe {
        vx_loader::detour(
            base + UPDATE_DYNAMIC_RVA,
            UPDATE_DYNAMIC_ENTRY,
            &[],
            hook_update_dynamic as *const () as usize,
            &ORIG_UPDATE_DYNAMIC,
        )
    } {
        Ok(()) => tracing::info!("night lighting: window clock and globe lamp hooks installed"),
        Err(why) => tracing::warn!(error = %why, "night lighting: failed to hook update_dynamic"),
    }
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub fn install(_blake3_hex: &str, _base: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_clock_tracks_hour_buttons_and_real_dates_both_ways() {
        for advance_date in [false, true] {
            let mut clock = WindowClock::default();
            let start = DateTime {
                year: 2026, month: 11, day: 10, hour: 23, ..Default::default()
            };
            let base = window_night(&start);
            for t in (23..=191).chain((0..191).rev()) {
                let c = DateTime {
                    day: start.day + if advance_date { t / 24 } else { 0 },
                    hour: t % 24, ..start
                };
                let result = clock.sample(&c);
                assert_eq!(result & 0x00ff_ffff, base + ((t + 12) / 24) as u32 - 1);
                assert_eq!(result >> 24, window_state(&c) >> 24);
                assert_eq!(clock.sample(&c), result);
            }
        }
    }

    #[test]
    fn distant_rooms_fade_without_reseeding() {
        let state = |hour| window_state(&DateTime {
            year: 2026, month: 11, day: 31, hour, ..Default::default()
        });
        assert_eq!(state(12) >> 24, 0);
        assert_eq!(state(5) >> 24, 255);
        assert_eq!(state(7) >> 24, 0);
        assert_eq!(state(17) >> 24, 0);
        assert_eq!(state(19) >> 24, 255);
        assert_eq!(state(18) >> 24, 128);
        assert_eq!(state(6) >> 24, 128);
        assert_eq!(state(18) & 0x00ff_ffff, state(23) & 0x00ff_ffff);
    }

    #[test]
    fn night_windows_follow_the_evening_date() {
        let night = |year, month, day, hour| window_night(&DateTime {
            year, month, day, hour, ..Default::default()
        });
        for ((y, m, d), (ny, nm, nd)) in [
            ((2025, 11, 31), (2026, 0, 1)),
            ((2024, 1, 28), (2024, 1, 29)),
            ((2024, 1, 29), (2024, 2, 1)),
            ((2100, 1, 28), (2100, 2, 1)),
            ((2000, 1, 29), (2000, 2, 1)),
            ((2026, 3, 30), (2026, 4, 1)),
            ((2026, 5, 14), (2026, 5, 15)),
        ] {
            let evening = night(y, m, d, 23);
            assert_eq!(evening, night(ny, nm, nd, 0));
            assert_eq!(evening, night(ny, nm, nd, 11));
            assert_eq!(evening + 1, night(ny, nm, nd, 12));
            assert_eq!(evening + 1, night(ny, nm, nd, 23));
        }
    }
}
