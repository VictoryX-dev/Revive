//! The mouse buttons as the 8 ms poll reads them (`VICTORYX_MOUSE_BUTTON_POLL`,
//! on by default; `0` goes back to the title window's button messages alone).
//!
//! Ported from skuza-oss/vodka (GPL-3.0-or-later): `crates/larp-hle/src/modules/gameinput/mnk.rs`
//! (`held_buttons`, `logical_buttons`, the click latch and the swallowed buttons).
//!
//! The title window's `WM_*BUTTONDOWN` / `UP` messages reach us when the
//! title pumps its messages, once a frame: a press (shoot, aim) waited up to a
//! frame for the next pump before the poll saw it, and its release too. The
//! poll now reads the buttons themselves (`GetAsyncKeyState`) as it reads the
//! keys. The messages still count presses, so a click shorter than the poll's
//! step, which the poll never saw down, is still pressed once (and the
//! existing tap keeping holds it until the title reads it); a press the poll
//! did see is not pressed again when its late message comes.
//!
//! A button already held when the mouse is captured (the click that captures
//! it, one held as the map or the `F10` menu closes) presses nothing until let
//! go, as with the messages alone.

/// The mouse buttons, a bit each, in the order of `mouse.rs`' `MB_*`: left,
/// right, middle, X1, X2.
pub(super) const BUTTONS: usize = 5;
/// The virtual keys of [`BUTTONS`] (`VK_LBUTTON`, `VK_RBUTTON`, `VK_MBUTTON`,
/// `VK_XBUTTON1`, `VK_XBUTTON2`).
#[cfg_attr(test, allow(dead_code))]
pub(super) const VKS: [u8; BUTTONS] = [0x01, 0x02, 0x04, 0x05, 0x06];
/// A click the poll did not see is pressed only while its message is this
/// fresh: how long ago the click itself was (the message's own time), not when
/// the title got round to it.
const TAP_KEEP_US: u64 = 500_000;
/// A press the poll saw stops waiting for its message once the title has
/// handled input from more than this after it (the poll's step and the
/// message clock's coarse ticks, with room to spare): input messages come in
/// order, so its message, if it comes at all, has come by then. A title that
/// stalls handles nothing meanwhile, so a press seen before a stall still
/// meets its late message and is not pressed again.
const SEEN_MARGIN_US: u64 = 50_000;

/// Whether `VICTORYX_MOUSE_BUTTON_POLL` (its value, if set) asks for the poll's
/// reading: on unless one of the usual off words.
pub(super) fn wanted_by(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        None => true,
        Some(v) => !matches!(v.as_str(), "0" | "off" | "false" | "no"),
    }
}

/// The physical buttons (`GetAsyncKeyState` reads the buttons as they are,
/// not as the user's swap of the left and right ones names them) as the
/// window's messages name them.
pub(super) fn logical(physical: u32, swapped: bool) -> u32 {
    if !swapped {
        return physical;
    }
    (physical & !0b11) | ((physical & 0b01) << 1) | ((physical & 0b10) >> 1)
}

/// The window's button-down messages since the start, per button, and when
/// the newest was clicked (µs, the poll's clock, from the message's own
/// time); `pump`: the newest time of any mouse or key message the title has
/// handled (read before the counts, so every down message up to it is counted).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct Downs {
    pub(super) count: [u32; BUTTONS],
    pub(super) at: [u64; BUTTONS],
    pub(super) pump: u64,
}

/// The poll's side: what it has seen of the buttons and their messages.
#[derive(Default, Debug)]
pub(super) struct Sampler {
    /// The capture this state is of (`sample`'s `capture`).
    capture: u64,
    /// Held when the mouse was captured, and not let go since.
    swallowed: u32,
    /// The buttons down at the last sample (not swallowed).
    previous: u32,
    /// The window's down messages counted so far.
    counted: [u32; BUTTONS],
    /// Presses the poll saw whose message has not come yet, and since when.
    seen: [u32; BUTTONS],
    seen_at: [u64; BUTTONS],
}

impl Sampler {
    pub(super) const NEW: Self = Self {
        capture: 0,
        swallowed: 0,
        previous: 0,
        counted: [0; BUTTONS],
        seen: [0; BUTTONS],
        seen_at: [0; BUTTONS],
    };

    /// The buttons down for the pad now, from the poll's `physical` reading
    /// (logical order), the window's `downs`, `held_at_capture` (the buttons
    /// down when capture `capture` began) and `now` (µs).
    pub(super) fn sample(&mut self, physical: u32, downs: &Downs, capture: u64, held_at_capture: u32, now: u64) -> u32 {
        if capture != self.capture {
            // A new capture: what came before it presses nothing.
            *self = Self { capture, swallowed: held_at_capture, counted: downs.count, ..Self::default() };
        }
        // A swallowed button let go is a button again.
        self.swallowed &= physical;
        let down = physical & !self.swallowed;
        let rising = down & !std::mem::replace(&mut self.previous, down);
        let mut out = down;
        for i in 0..BUTTONS {
            let bit = 1u32 << i;
            let new = downs.count[i].wrapping_sub(self.counted[i]).min(8);
            self.counted[i] = downs.count[i];
            if rising & bit != 0 {
                self.seen[i] = (self.seen[i] + 1).min(4);
                self.seen_at[i] = now;
            }
            // The newest message is of a click after the seen press: that
            // press's own message, if it came, is among these, and at least
            // one of them is a click the poll did not see.
            if self.seen[i] != 0 && new != 0 && downs.at[i] > self.seen_at[i] + SEEN_MARGIN_US {
                self.seen[i] = 0;
            }
            let matched = new.min(self.seen[i]);
            self.seen[i] -= matched;
            // A click the poll never saw down: pressed once, now.
            if new > matched
                && physical & bit == 0
                && now.saturating_sub(downs.at[i]) <= TAP_KEEP_US
            {
                out |= bit;
            }
            // The title has handled input from well after the seen press: its
            // message is not coming (it went elsewhere), stop waiting for it.
            if self.seen[i] != 0 && downs.pump > self.seen_at[i] + SEEN_MARGIN_US {
                self.seen[i] = 0;
            }
        }
        out
    }

    /// While the buttons go to nothing (input held back, or another process
    /// has the focus): the messages meanwhile press nothing later, and no seen
    /// press waits for its message. With `swallow_held`, buttons held now
    /// press nothing until let go (as at a capture); without, a button held
    /// through counts as held, not as a new press.
    pub(super) fn hold_back(&mut self, physical: u32, downs: &Downs, swallow_held: bool) {
        self.counted = downs.count;
        self.seen = [0; BUTTONS];
        if swallow_held {
            self.swallowed = physical;
        } else {
            self.swallowed &= physical;
        }
        self.previous = physical & !self.swallowed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: u32 = 1;
    const R: u32 = 2;

    fn press(d: &mut Downs, i: usize, at: u64) {
        d.count[i] += 1;
        d.at[i] = at;
    }

    #[test]
    fn the_poll_is_on_unless_turned_off() {
        assert!(wanted_by(None));
        assert!(wanted_by(Some("1")));
        assert!(!wanted_by(Some("0")));
        assert!(!wanted_by(Some(" Off ")));
    }

    #[test]
    fn swapped_buttons_trade_left_and_right_only() {
        assert_eq!(logical(0b1_1101, false), 0b1_1101);
        assert_eq!(logical(L, true), R);
        assert_eq!(logical(R, true), L);
        assert_eq!(logical(L | R | 0b100, true), L | R | 0b100);
        assert_eq!(logical(0b1_0001, true), 0b1_0010);
    }

    #[test]
    fn a_press_shows_at_the_poll_before_its_message_and_is_not_pressed_again_by_it() {
        let mut s = Sampler::default();
        let mut d = Downs::default();
        assert_eq!(s.sample(0, &d, 1, 0, 0), 0);
        // Down at the poll; the title has not pumped its message yet.
        assert_eq!(s.sample(L, &d, 1, 0, 8_000), L);
        assert_eq!(s.sample(L, &d, 1, 0, 16_000), L);
        // Let go before the message comes (a short click, a slow frame).
        assert_eq!(s.sample(0, &d, 1, 0, 24_000), 0);
        press(&mut d, 0, 30_000);
        assert_eq!(s.sample(0, &d, 1, 0, 32_000), 0, "the late message of a seen press presses nothing");
        assert_eq!(s.sample(0, &d, 1, 0, 40_000), 0);
    }

    #[test]
    fn a_click_between_two_polls_is_pressed_once_from_its_message() {
        let mut s = Sampler::default();
        let mut d = Downs::default();
        assert_eq!(s.sample(0, &d, 1, 0, 0), 0);
        press(&mut d, 1, 5_000);
        assert_eq!(s.sample(0, &d, 1, 0, 8_000), R);
        assert_eq!(s.sample(0, &d, 1, 0, 16_000), 0);
        // A message too old (input was held meanwhile) presses nothing.
        press(&mut d, 1, 20_000);
        assert_eq!(s.sample(0, &d, 1, 0, 20_000 + TAP_KEEP_US + 1), 0);
    }

    #[test]
    fn the_capturing_click_and_buttons_held_into_a_capture_press_nothing_until_let_go() {
        let mut s = Sampler::default();
        let mut d = Downs::default();
        // Messages from before the capture are not this capture's.
        press(&mut d, 1, 1_000);
        assert_eq!(s.sample(L | R, &d, 7, L | R, 2_000), 0);
        assert_eq!(s.sample(L | R, &d, 7, L | R, 10_000), 0);
        // Right let go, left still held: still nothing.
        assert_eq!(s.sample(L, &d, 7, L | R, 18_000), 0);
        // Left let go, then pressed again: now it shoots.
        assert_eq!(s.sample(0, &d, 7, L | R, 26_000), 0);
        assert_eq!(s.sample(L, &d, 7, L | R, 34_000), L);
    }

    #[test]
    fn a_seen_press_whose_message_never_comes_stops_waiting_for_it() {
        let mut s = Sampler::default();
        let mut d = Downs::default();
        assert_eq!(s.sample(L, &d, 1, 0, 0), L);
        assert_eq!(s.sample(0, &d, 1, 0, 8_000), 0);
        // Later, a click the poll misses: its message presses it.
        press(&mut d, 0, SEEN_MARGIN_US + 10_000);
        assert_eq!(s.sample(0, &d, 1, 0, SEEN_MARGIN_US + 16_000), L);
    }

    #[test]
    fn a_seen_press_stops_waiting_once_the_title_handled_later_input() {
        let mut s = Sampler::default();
        let mut d = Downs::default();
        assert_eq!(s.sample(L, &d, 1, 0, 0), L);
        assert_eq!(s.sample(0, &d, 1, 0, 8_000), 0);
        // A key message from well after it: the press's message is not coming.
        d.pump = SEEN_MARGIN_US + 1;
        assert_eq!(s.sample(0, &d, 1, 0, SEEN_MARGIN_US + 8_000), 0);
        // So a missed click's message, even one stamped close by, presses.
        press(&mut d, 0, SEEN_MARGIN_US + 2);
        assert_eq!(s.sample(0, &d, 1, 0, SEEN_MARGIN_US + 16_000), L);
    }

    #[test]
    fn a_press_seen_before_a_long_stall_is_not_pressed_again_by_its_late_message() {
        let mut s = Sampler::default();
        let mut d = Downs::default();
        assert_eq!(s.sample(0, &d, 1, 0, 0), 0);
        // Clicked at 6 ms; the poll sees it down, then up, while the title stalls.
        assert_eq!(s.sample(L, &d, 1, 0, 8_000), L);
        let mut now = 16_000;
        while now < 408_000 {
            assert_eq!(s.sample(0, &d, 1, 0, now), 0);
            now += 8_000;
        }
        // The title resumes and handles the click (its own time: 6 ms) and the
        // release: the same click, not pressed a second time.
        press(&mut d, 0, 6_000);
        d.pump = 7_000;
        assert_eq!(s.sample(0, &d, 1, 0, now), 0);
        assert_eq!(s.sample(0, &d, 1, 0, now + 8_000), 0);
        // A later click the poll missed is still pressed.
        press(&mut d, 0, now + 10_000);
        d.pump = now + 10_000;
        assert_eq!(s.sample(0, &d, 1, 0, now + 16_000), L);
    }

    #[test]
    fn a_click_stamped_long_ago_presses_nothing_however_late_its_message_comes() {
        let mut s = Sampler::default();
        let mut d = Downs::default();
        assert_eq!(s.sample(0, &d, 1, 0, 0), 0);
        // A click between polls at 5 ms whose message waits out a 600 ms stall.
        press(&mut d, 1, 5_000);
        assert_eq!(s.sample(0, &d, 1, 0, 605_000), 0);
    }

    #[test]
    fn held_back_buttons_press_nothing_afterwards() {
        let mut s = Sampler::default();
        let mut d = Downs::default();
        assert_eq!(s.sample(0, &d, 1, 0, 0), 0);
        // Input held back: a click comes and goes meanwhile, a press is held through.
        press(&mut d, 0, 10_000);
        s.hold_back(R, &d, false);
        s.hold_back(R, &d, false);
        // Held back no more: the click is not pressed late, the held button is held.
        assert_eq!(s.sample(R, &d, 1, 0, 24_000), R);
        assert_eq!(s.sample(0, &d, 1, 0, 32_000), 0);
        // Another process had the focus: what is held as it comes back waits for a let-go.
        s.hold_back(L, &d, true);
        assert_eq!(s.sample(L, &d, 1, 0, 40_000), 0);
        assert_eq!(s.sample(0, &d, 1, 0, 48_000), 0);
        assert_eq!(s.sample(L, &d, 1, 0, 56_000), L);
    }
}
