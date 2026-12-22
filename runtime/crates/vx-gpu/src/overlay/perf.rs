//! The performance HUD's key and the counts it is made from: F9 shows and hides the HUD
//! (`super::hud`), Shift+F9 goes to its next preset; the presents made, the frame line's
//! per-second figures ([`second`], [`submit_ms`]) and frame generation's state. Shown from the
//! start with `VICTORYX_PERF_OVERLAY` (`1`, `mini` for the compact preset, or a preset's name).
//! The settings menu, in the middle, shows beside it.
//!
//! Hidden, a present reads one atomic here (and, at most every 50 ms, F9: [`poll_key`]). Shown,
//! each of the title's frames at the host's present notes its time (`super::hud::frame`).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The HUD shown or not, in r6's words (the settings menu's and the launcher's start values):
/// off, small (the compact preset) or medium (the preset chosen).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    Off = 0,
    Small = 1,
    Medium = 2,
}

impl Size {
    pub fn of(n: u32) -> Size {
        match n % 3 {
            1 => Size::Small,
            2 => Size::Medium,
            _ => Size::Off,
        }
    }
}

/// The HUD now: off, or shown (medium).
pub fn size() -> Size {
    if super::hud::shown() { Size::Medium } else { Size::Off }
}

/// Shows the HUD (small: with the compact preset) or hides it.
pub fn set_size(size: Size) {
    if size == Size::Small {
        super::hud::set("preset", "compact");
    }
    super::hud::set_shown(size != Size::Off);
}

/// Whether F9 is held, as last seen.
static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// F9 seen held or not (by the title's input or by [`poll_key`]): a press shows or hides the HUD,
/// with Shift held goes to the next preset.
pub fn key(held: bool) {
    if HELD.swap(held, Ordering::AcqRel) != held && held {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        // SAFETY: a plain query of a key's state, at a press only.
        let shift = unsafe { GetAsyncKeyState(0x10) } as u16 & 0x8000 != 0;
        if shift {
            super::hud::next_preset();
        } else {
            toggle();
        }
    }
}

/// F9 read while the game's window has the focus, at most every [`POLL_EVERY_MS`]: the title does not
/// poll its input at every moment (at the start, while it loads), and a press then was lost. (A
/// press is held for longer than that, and the queries are system calls: not made at each present.)
fn poll_key() {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
    let last = LAST.load(Ordering::Relaxed);
    if last != 0 && now - last < POLL_EVERY_MS {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0u32;
    // SAFETY: plain queries of the foreground window and the key's state.
    let ours = unsafe {
        let window = GetForegroundWindow();
        !window.is_invalid() && GetWindowThreadProcessId(window, Some(&mut pid)) != 0 && pid == std::process::id()
    };
    if ours {
        // SAFETY: as above.
        key(unsafe { GetAsyncKeyState(0x78) } as u16 & 0x8000 != 0);
    }
}

/// The time between two readings of F9 by [`poll_key`].
const POLL_EVERY_MS: u64 = 50;

/// Shows the HUD, or hides it.
pub fn toggle() {
    super::hud::toggle();
}

/// Frame generation now: frames shown for each of the title's (0: off), its name, whether it is
/// AMD's (one added to each), and whether Streamline presents the generated frames (our presents
/// then count only the title's).
pub(super) fn generation() -> (u32, &'static str, bool, bool) {
    if crate::slfg::live() {
        let n = crate::slfg::shown_per_frame();
        return if n > 1 { (n, "DLSS", false, true) } else { (0, "", false, true) };
    }
    match crate::dlssfg::running() {
        Some(g) => (
            crate::dlssfg::generated_each() + 1,
            g.name(),
            matches!(g, crate::dlssfg::Generator::Fsr | crate::dlssfg::Generator::Ditto),
            false,
        ),
        None => (0, "", false, false),
    }
}

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);
/// Latest DXGI `GetLastPresentCount()` while AMD's FSR proxy swap chain is
/// armed (`(1 << 63) | count`, or `0` when inactive).
static PROXY_PRESENTS: AtomicU64 = AtomicU64::new(0);
const PROXY_PRESENT_TAG: u64 = 1 << 63;

/// Present counter sampled either from the layer's own counter or directly from
/// DXGI's `GetLastPresentCount()` when AMD's FSR proxy swap chain owns pacing.
/// Ported from `larpcity/larp#3624` (GPL-3.0-or-later).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PresentCount {
    Layer(u64),
    Proxy(u32),
}

impl PresentCount {
    pub(super) fn since(self, previous: Self) -> Option<u64> {
        match (self, previous) {
            (Self::Layer(now), Self::Layer(before)) => now.checked_sub(before),
            (Self::Proxy(now), Self::Proxy(before)) => {
                let delta = now.wrapping_sub(before);
                (delta <= i32::MAX as u32).then_some(u64::from(delta))
            }
            _ => None,
        }
    }
}

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// Swap chain presents so far (using DXGI's `GetLastPresentCount()` while AMD's
/// FSR proxy swap chain is armed).
pub(super) fn presents() -> PresentCount {
    let tagged = PROXY_PRESENTS.load(Ordering::Relaxed);
    if tagged & PROXY_PRESENT_TAG != 0 {
        PresentCount::Proxy(tagged as u32)
    } else {
        PresentCount::Layer(PRESENTS.load(Ordering::Relaxed))
    }
}

/// The frame line's figures of its last second, as f32 bits (NaN before
/// the first): the card's busy share in percent (NaN too while it is not
/// known), the megabytes of title memory a frame copied, and the
/// milliseconds a frame's submissions took to prepare.
static BUSY: AtomicU32 = AtomicU32::new(u32::MAX);
static COPIED: AtomicU32 = AtomicU32::new(u32::MAX);
static SUBMIT: AtomicU32 = AtomicU32::new(u32::MAX);

/// The frame line's figures of the second just counted (`host`'s meter).
pub(crate) fn second(busy_percent: Option<f64>, copied_mb: f64) {
    BUSY.store(
        (busy_percent.unwrap_or(f64::NAN) as f32).to_bits(),
        Ordering::Relaxed,
    );
    COPIED.store((copied_mb as f32).to_bits(), Ordering::Relaxed);
}

/// The milliseconds a frame's submissions took to prepare over the second just counted (`host`'s
/// meter).
pub(crate) fn submit_ms(ms: f64) {
    SUBMIT.store((ms as f32).to_bits(), Ordering::Relaxed);
}

/// The last second's busy share, megabytes copied a frame and submission time a frame, each
/// none until known.
pub(super) fn seconds() -> (Option<f32>, Option<f32>, Option<f32>) {
    let read = |v: &AtomicU32| Some(f32::from_bits(v.load(Ordering::Relaxed))).filter(|v| v.is_finite());
    (read(&BUSY), read(&COPIED), read(&SUBMIT))
}

/// One of the title's frames reached the host's present (on either path).
pub(crate) fn frame(proxy_chain: Option<&windows::Win32::Graphics::Dxgi::IDXGISwapChain3>) {
    if let Some(chain) = proxy_chain {
        // SAFETY: the presenter holds the live swap chain.
        if let Ok(count) = unsafe { chain.GetLastPresentCount() } {
            PROXY_PRESENTS.store(PROXY_PRESENT_TAG | u64::from(count), Ordering::Relaxed);
        } else {
            PROXY_PRESENTS.store(0, Ordering::Relaxed);
        }
    } else if PROXY_PRESENTS.load(Ordering::Relaxed) != 0 {
        PROXY_PRESENTS.store(0, Ordering::Relaxed);
    }
    poll_key();
    if super::hud::shown() {
        super::hud::frame();
    }
}

/// Frame times (ms) for the 1% low, 0.1% low, and longest frame: the
/// mean duration of the slowest fraction of title frames.
pub(super) fn frame_lows(times: impl ExactSizeIterator<Item = f32>) -> Option<[f32; 3]> {
    let count = times.len();
    if count < 100 {
        return None;
    }
    let mut samples: Vec<_> = times.collect();
    let one = count.div_ceil(100);
    let tenth = count.div_ceil(1000);
    let descending = |a: &f32, b: &f32| b.total_cmp(a);
    samples.select_nth_unstable_by(one - 1, descending);
    let tail = &mut samples[..one];
    tail.sort_unstable_by(descending);
    Some([tail.iter().sum::<f32>() / one as f32, tail[..tenth].iter().sum::<f32>() / tenth as f32, tail[0]])
}

#[cfg(test)]
#[test]
fn frame_lows_match_the_sorted_tail_across_cutoffs_and_ties() {
    for n in [0usize, 99, 100, 101, 200, 999, 1000, 1001, 3600] {
        let mut times: Vec<_> = (0..n).map(|i| (i * 37 % 53 + 5) as f32).collect();
        let got = frame_lows(times.iter().copied());
        if n < 100 {
            assert_eq!(got, None);
            continue;
        }
        times.sort_by(|a, b| b.total_cmp(a));
        let mean = |k: usize| times[..k].iter().sum::<f32>() / k as f32;
        assert_eq!(got, Some([mean(n.div_ceil(100)), mean(n.div_ceil(1000)), times[0]]));
    }
}

#[cfg(test)]
#[test]
fn present_count_handles_wrap_and_source_switch() {
    assert_eq!(PresentCount::Layer(10).since(PresentCount::Layer(4)), Some(6));
    assert_eq!(PresentCount::Layer(4).since(PresentCount::Layer(10)), None);
    assert_eq!(PresentCount::Proxy(2).since(PresentCount::Proxy(u32::MAX - 1)), Some(4));
    assert_eq!(PresentCount::Proxy(5).since(PresentCount::Proxy(10)), None);
    assert_eq!(PresentCount::Proxy(5).since(PresentCount::Layer(5)), None);
    assert_eq!(PresentCount::Layer(5).since(PresentCount::Proxy(5)), None);
}
#[cfg(test)]
mod perf_tests {
    use super::super::hud;
    use super::*;

    /// The tests that show or hide the HUD share its shown state and preset.
    static UI: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The tests that read and write the module's counters share them.
    static COUNTERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Puts the module's counters back however the test ends.
    struct Restored {
        busy: u32,
        copied: u32,
        submit: u32,
        presents: u64,
        proxy: u64,
    }

    impl Restored {
        fn save() -> Self {
            Restored {
                busy: BUSY.load(Ordering::Relaxed),
                copied: COPIED.load(Ordering::Relaxed),
                submit: SUBMIT.load(Ordering::Relaxed),
                presents: PRESENTS.load(Ordering::Relaxed),
                proxy: PROXY_PRESENTS.load(Ordering::Relaxed),
            }
        }
    }

    impl Drop for Restored {
        fn drop(&mut self) {
            BUSY.store(self.busy, Ordering::Relaxed);
            COPIED.store(self.copied, Ordering::Relaxed);
            SUBMIT.store(self.submit, Ordering::Relaxed);
            PRESENTS.store(self.presents, Ordering::Relaxed);
            PROXY_PRESENTS.store(self.proxy, Ordering::Relaxed);
        }
    }

    #[test]
    fn size_of_takes_three_remainders_and_the_values_stay() {
        assert_eq!(
            (Size::Off as u32, Size::Small as u32, Size::Medium as u32),
            (0, 1, 2)
        );
        for (n, want) in [
            (0, Size::Off),
            (1, Size::Small),
            (2, Size::Medium),
            (3, Size::Off),
            (4, Size::Small),
            (5, Size::Medium),
        ] {
            assert_eq!(Size::of(n), want, "{n}");
        }
        assert_eq!(Size::of(u32::MAX), Size::Off);
        assert_eq!(Size::of(u32::MAX - 1), Size::Medium);
        assert_eq!(Size::of(u32::MAX - 2), Size::Small);
    }

    #[test]
    fn set_size_shows_compacts_hides_and_toggle_flips() {
        let _ui = UI.lock().unwrap_or_else(|e| e.into_inner());
        let before = hud::shown();
        let preset_before = hud::config().preset;
        set_size(Size::Off);
        assert!(!hud::shown());
        assert_eq!(size(), Size::Off);
        set_size(Size::Small);
        assert!(hud::shown());
        assert_eq!(hud::config().preset.key(), "compact");
        // Small is only the preset it picks: shown always reads as medium.
        assert_eq!(size(), Size::Medium);
        set_size(Size::Medium);
        assert!(hud::shown());
        assert_eq!(hud::config().preset.key(), "compact");
        toggle();
        assert!(!hud::shown());
        assert_eq!(size(), Size::Off);
        toggle();
        assert!(hud::shown());
        assert_eq!(size(), Size::Medium);
        set_size(Size::Off);
        assert!(!hud::shown());
        assert_eq!(hud::config().preset.key(), "compact");
        let _ = hud::set("preset", preset_before.key());
        hud::set_shown(before);
    }

    #[test]
    fn key_acts_at_the_press_edge_only() {
        let _ui = UI.lock().unwrap_or_else(|e| e.into_inner());
        let before = hud::shown();
        let preset_before = hud::config().preset;
        set_size(Size::Off);
        key(false);
        assert!(!hud::shown(), "a release while off does nothing");
        key(true);
        // A press either toggles the HUD on or, with Shift held, goes to the next preset.
        assert!(hud::shown(), "the press shows the HUD");
        let after = hud::config().preset;
        assert!(
            after == preset_before || after == preset_before.next(),
            "{} -> {}",
            preset_before.key(),
            after.key()
        );
        key(true);
        assert!(hud::shown(), "held is not pressed again");
        assert_eq!(hud::config().preset, after);
        key(false);
        assert!(hud::shown(), "the release keeps it shown");
        assert_eq!(hud::config().preset, after);
        key(false);
        assert_eq!(hud::config().preset, after);
        let _ = hud::set("preset", preset_before.key());
        hud::set_shown(before);
    }

    #[test]
    fn second_submit_and_seconds_store_f32_bits_and_drop_non_finite() {
        let _counters = COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = Restored::save();
        BUSY.store(u32::MAX, Ordering::Relaxed);
        COPIED.store(f32::NAN.to_bits(), Ordering::Relaxed);
        SUBMIT.store(f32::INFINITY.to_bits(), Ordering::Relaxed);
        assert_eq!(seconds(), (None, None, None));
        second(Some(42.5), 2.25);
        assert_eq!(seconds(), (Some(42.5), Some(2.25), None));
        submit_ms(1.5);
        assert_eq!(seconds(), (Some(42.5), Some(2.25), Some(1.5)));
        second(None, 4.0);
        assert_eq!(seconds(), (None, Some(4.0), Some(1.5)));
        second(Some(f64::NAN), f64::INFINITY);
        assert_eq!(seconds(), (None, None, Some(1.5)));
        second(Some(f64::NEG_INFINITY), -0.5);
        assert_eq!(seconds(), (None, Some(-0.5), Some(1.5)));
        // Too large for an f32: it becomes an infinity and reads as unknown.
        second(Some(1e40), 1e39);
        assert_eq!(seconds(), (None, None, Some(1.5)));
        submit_ms(f64::NAN);
        assert_eq!(seconds().2, None);
        submit_ms(0.0);
        assert_eq!(seconds().2, Some(0.0));
        second(Some(33.333333), 0.1);
        assert_eq!(
            seconds(),
            (Some(33.333333_f64 as f32), Some(0.1_f64 as f32), Some(0.0))
        );
    }

    #[test]
    fn presents_counts_layer_presents_and_decodes_the_proxy_tag() {
        let _counters = COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = Restored::save();
        PRESENTS.store(0, Ordering::Relaxed);
        PROXY_PRESENTS.store(0, Ordering::Relaxed);
        assert_eq!(presents(), PresentCount::Layer(0));
        presented();
        presented();
        presented();
        assert_eq!(presents(), PresentCount::Layer(3));
        // The proxy swap chain's count is tagged in the top bit and read as a u32.
        PROXY_PRESENTS.store(PROXY_PRESENT_TAG | 41, Ordering::Relaxed);
        assert_eq!(presents(), PresentCount::Proxy(41));
        presented();
        assert_eq!(
            presents(),
            PresentCount::Proxy(41),
            "the layer's own count does not show while the proxy's does"
        );
        assert_eq!(PRESENTS.load(Ordering::Relaxed), 4);
        PROXY_PRESENTS.store(PROXY_PRESENT_TAG, Ordering::Relaxed);
        assert_eq!(presents(), PresentCount::Proxy(0));
        PROXY_PRESENTS.store(PROXY_PRESENT_TAG | u64::from(u32::MAX), Ordering::Relaxed);
        assert_eq!(presents(), PresentCount::Proxy(u32::MAX));
        PROXY_PRESENTS.store(0, Ordering::Relaxed);
        assert_eq!(presents(), PresentCount::Layer(4));
        // The proxy's delta wraps and counts only a forward step of at most i32::MAX.
        assert_eq!(
            PresentCount::Proxy(0x7fff_ffff).since(PresentCount::Proxy(0)),
            Some(0x7fff_ffff)
        );
        assert_eq!(
            PresentCount::Proxy(0x8000_0000).since(PresentCount::Proxy(0)),
            None
        );
        assert_eq!(
            PresentCount::Proxy(0).since(PresentCount::Proxy(0x7fff_ffff)),
            None
        );
        assert_eq!(
            PresentCount::Proxy(0).since(PresentCount::Proxy(u32::MAX)),
            Some(1)
        );
        assert_eq!(
            PresentCount::Layer(u64::MAX).since(PresentCount::Layer(0)),
            Some(u64::MAX)
        );
        assert_eq!(
            PresentCount::Layer(0).since(PresentCount::Layer(u64::MAX)),
            None
        );
        assert_eq!(PresentCount::Proxy(1).since(PresentCount::Layer(1)), None);
        assert_eq!(PresentCount::Layer(1).since(PresentCount::Proxy(1)), None);
    }

    #[test]
    fn frame_without_a_proxy_chain_clears_the_proxy_count() {
        let _ui = UI.lock().unwrap_or_else(|e| e.into_inner());
        let _counters = COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = Restored::save();
        let before = hud::shown();
        set_size(Size::Off);
        assert!(!hud::shown());
        PRESENTS.store(9, Ordering::Relaxed);
        PROXY_PRESENTS.store(PROXY_PRESENT_TAG | 3, Ordering::Relaxed);
        assert_eq!(presents(), PresentCount::Proxy(3));
        frame(None);
        assert_eq!(PRESENTS.load(Ordering::Relaxed), 9);
        assert_eq!(PROXY_PRESENTS.load(Ordering::Relaxed), 0);
        assert_eq!(presents(), PresentCount::Layer(9));
        frame(None);
        assert_eq!(presents(), PresentCount::Layer(9));
        hud::set_shown(before);
    }

    #[test]
    fn frame_lows_orders_nan_and_infinities_and_reads_a_plain_list() {
        let all = vec![16.0f32; 100];
        assert_eq!(frame_lows(all.into_iter()), Some([16.0, 16.0, 16.0]));
        let nan = frame_lows(std::iter::repeat_n(f32::NAN, 100)).expect("100 samples");
        assert!(nan.iter().all(|v| v.is_nan()), "{nan:?}");
        let mixed: Vec<f32> = (0..100)
            .map(|i| {
                if i < 50 {
                    f32::INFINITY
                } else {
                    f32::NEG_INFINITY
                }
            })
            .collect();
        let mixed = frame_lows(mixed.into_iter()).expect("100 samples");
        assert_eq!(mixed, [f32::INFINITY; 3]);
        // NaN sorts above an infinity: both in the tail make every figure NaN.
        let one_nan: Vec<f32> = (0..100)
            .map(|i| if i == 99 { f32::NAN } else { f32::INFINITY })
            .collect();
        let one_nan = frame_lows(one_nan.into_iter()).expect("100 samples");
        assert!(one_nan.iter().all(|v| v.is_nan()), "{one_nan:?}");
    }

    #[test]
    fn generation_is_off_without_a_frame_generator() {
        assert_eq!(generation(), (0, "", false, false));
    }
}
