//! The performance HUD's key and the counts it is made from: F9 shows and hides the HUD
//! (`super::hud`), Shift+F9 goes to its next preset; the presents made, the frame line's
//! per-second figures ([`second`], [`submit_ms`]) and frame generation's state. Shown from the
//! start with `REVIVE_PERF_OVERLAY` (`1`, `mini` for the compact preset, or a preset's name).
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
/// AMD's (one added to each), and whether Streamline or XeFG presents the generated frames (our
/// presents then count only the title's).
pub(super) fn generation() -> (u32, &'static str, bool, bool) {
    if crate::slfg::live() {
        let n = crate::slfg::shown_per_frame();
        return if n > 1 { (n, "DLSS", false, true) } else { (0, "", false, true) };
    }
    if let Some(xefg) = xefg_generation(crate::xefg::generated_each()) {
        return xefg;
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

/// [`generation`] while XeFG generated `generated` frames at the last present (none at 0). Its swap
/// chain shows them within our one Present, and `dlssfg::running` does not know of it.
fn xefg_generation(generated: u32) -> Option<(u32, &'static str, bool, bool)> {
    (generated > 0).then(|| (generated + 1, "XeFG", false, true))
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
    // F9 first: the frame that shows the HUD also takes the count its first figures start from.
    poll_key();
    let shown = super::hud::shown();
    note_proxy(
        &PROXY_PRESENTS,
        shown,
        // SAFETY: the presenter holds the live swap chain.
        proxy_chain.map(|chain| move || unsafe { chain.GetLastPresentCount() }.ok()),
    );
    if shown {
        super::hud::frame();
    }
}

/// Keeps the proxy swap chain's present count in `to` (0: no proxy, or no answer). Only the HUD
/// reads it, so while that is hidden the chain is not asked; what is left in `to` is replaced
/// here before `super::hud::frame` starts the next showing's painting thread.
fn note_proxy(to: &AtomicU64, shown: bool, count: Option<impl FnOnce() -> Option<u32>>) {
    if shown {
        let tagged = count.and_then(|read| read()).map_or(0, |n| PROXY_PRESENT_TAG | u64::from(n));
        to.store(tagged, Ordering::Relaxed);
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
#[test]
fn xefg_frames_are_reported_as_presented_outside_our_count() {
    assert_eq!(xefg_generation(0), None);
    assert_eq!(xefg_generation(1), Some((2, "XeFG", false, true)));
    assert_eq!(xefg_generation(3), Some((4, "XeFG", false, true)));
}

#[cfg(test)]
#[test]
fn the_proxy_chain_is_asked_only_while_the_hud_shows() {
    let kept = AtomicU64::new(0);
    let asked = &std::cell::Cell::new(0);
    let answer = |n: Option<u32>| {
        move || {
            asked.set(asked.get() + 1);
            n
        }
    };
    note_proxy(&kept, false, Some(answer(Some(7))));
    assert_eq!((asked.get(), kept.load(Ordering::Relaxed)), (0, 0));
    // Shown: a count of 0 is still told from no proxy.
    for n in [0, 7, u32::MAX] {
        note_proxy(&kept, true, Some(answer(Some(n))));
        assert_eq!(kept.load(Ordering::Relaxed), PROXY_PRESENT_TAG | u64::from(n));
    }
    assert_eq!(asked.get(), 3);
    // No answer, or the proxy gone: back to the layer's own count.
    note_proxy(&kept, true, Some(answer(None)));
    assert_eq!(kept.load(Ordering::Relaxed), 0);
    note_proxy(&kept, true, Some(answer(Some(9))));
    note_proxy(&kept, true, None::<fn() -> Option<u32>>);
    assert_eq!(kept.load(Ordering::Relaxed), 0);
}
