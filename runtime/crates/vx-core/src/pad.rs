//! The keyboard's stand-in gamepad: which key drives each gamepad control.
//!
//! Input reads the keys through it, and anything that shows a control to
//! the player names the key from it, so both agree. It knows nothing of
//! readings or devices.

/// The Windows virtual key of Backspace.
pub const VK_BACK: u8 = 0x08;
/// The Windows virtual key of Tab.
pub const VK_TAB: u8 = 0x09;
/// The Windows virtual key of Enter.
pub const VK_RETURN: u8 = 0x0D;
/// The Windows virtual key of Esc.
pub const VK_ESCAPE: u8 = 0x1B;
/// The Windows virtual key of the left arrow.
pub const VK_LEFT: u8 = 0x25;
/// The Windows virtual key of the up arrow.
pub const VK_UP: u8 = 0x26;
/// The Windows virtual key of the right arrow.
pub const VK_RIGHT: u8 = 0x27;
/// The Windows virtual key of the down arrow.
pub const VK_DOWN: u8 = 0x28;

/// Declares the gamepad's controls and the list of all of them from one
/// list, so that the list cannot miss a control.
macro_rules! pad_controls {
    ($($control:ident),* $(,)?) => {
        /// A control of a gamepad.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum PadControl {
            $($control),*
        }

        impl PadControl {
            /// Every control, in the order declared.
            pub const ALL: &[Self] = &[$(Self::$control),*];
        }
    };
}

pad_controls!(
    Menu,
    View,
    A,
    B,
    X,
    Y,
    Up,
    Down,
    Left,
    Right,
    LeftShoulder,
    RightShoulder,
    LeftStick,
    RightStick,
    LeftTrigger,
    RightTrigger,
    LeftStickUp,
    LeftStickDown,
    LeftStickLeft,
    LeftStickRight,
    RightStickUp,
    RightStickDown,
    RightStickLeft,
    RightStickRight,
);

/// The virtual key that drives `control` on the keyboard's stand-in gamepad;
/// README lists them.
#[must_use]
pub const fn fallback_key(control: PadControl) -> u8 {
    match control {
        PadControl::Menu => VK_ESCAPE,
        PadControl::View => VK_TAB,
        PadControl::A => VK_RETURN,
        PadControl::B => VK_BACK,
        PadControl::X => b'X',
        PadControl::Y => b'Y',
        PadControl::Up => VK_UP,
        PadControl::Down => VK_DOWN,
        PadControl::Left => VK_LEFT,
        PadControl::Right => VK_RIGHT,
        PadControl::LeftShoulder => b'Q',
        PadControl::RightShoulder => b'E',
        PadControl::LeftStick => b'F',
        PadControl::RightStick => b'H',
        PadControl::LeftTrigger => b'Z',
        PadControl::RightTrigger => b'C',
        PadControl::LeftStickUp => b'W',
        PadControl::LeftStickDown => b'S',
        PadControl::LeftStickLeft => b'A',
        PadControl::LeftStickRight => b'D',
        PadControl::RightStickUp => b'I',
        PadControl::RightStickDown => b'K',
        PadControl::RightStickLeft => b'J',
        PadControl::RightStickRight => b'L',
    }
}

/// Where the stand-in pad's letters are on the keyboard: scan code (set 1) and the letter a
/// US layout prints there. These letters are read by their place, not by what a layout
/// prints on them, so the same keys are under the fingers on every layout (Z/Q/S/D on
/// AZERTY); other letters are read as the layout prints them.
pub const LETTER_POSITIONS: [(u32, u8); 17] = [
    (0x10, b'Q'),
    (0x11, b'W'),
    (0x12, b'E'),
    (0x13, b'R'),
    (0x15, b'Y'),
    (0x17, b'I'),
    (0x1E, b'A'),
    (0x1F, b'S'),
    (0x20, b'D'),
    (0x21, b'F'),
    (0x23, b'H'),
    (0x24, b'J'),
    (0x25, b'K'),
    (0x26, b'L'),
    (0x2C, b'Z'),
    (0x2D, b'X'),
    (0x2E, b'C'),
];

/// The scan code of the stand-in pad's letter `vk` on a US layout.
#[must_use]
pub fn letter_position(vk: u8) -> Option<u32> {
    LETTER_POSITIONS.iter().find(|(_, letter)| *letter == vk).map(|&(scan, _)| scan)
}

/// The key a layout has where the US layout has `letter`, for the letters read by their
/// place ([`LETTER_POSITIONS`]); `scan_to_vk` is the layout's scan code to virtual key
/// (`MapVirtualKeyExW`). Any other key, or a place where the layout has no letter: `letter`.
#[must_use]
pub fn letter_in_layout(letter: u8, scan_to_vk: impl Fn(u32) -> u32) -> u8 {
    match letter_position(letter).map(scan_to_vk) {
        Some(vk @ 0x41..=0x5A) => vk as u8,
        _ => letter,
    }
}

#[cfg(test)]
mod tests {
    use super::{PadControl, fallback_key, letter_in_layout};

    /// An AZERTY layout's letters at the US letters' places (A and Q, W and Z swapped;
    /// the US M place holds a comma).
    fn azerty(scan: u32) -> u32 {
        match scan {
            0x10 => u32::from(b'A'),
            0x11 => u32::from(b'Z'),
            0x1E => u32::from(b'Q'),
            0x2C => u32::from(b'W'),
            0x32 => 0xBC,
            0x12 => u32::from(b'E'),
            0x1F => u32::from(b'S'),
            0x20 => u32::from(b'D'),
            _ => 0,
        }
    }

    #[test]
    fn the_letters_read_by_place_are_named_as_the_layout_prints_them() {
        let shown = |letter| letter_in_layout(letter, azerty);
        // W/A/S/D are Z/Q/S/D on AZERTY; Q (left shoulder) is A there, Z (left trigger) W.
        assert_eq!(b"WASDQZ".map(shown), *b"ZQSDAW");
        // M is read as the layout prints it, so it keeps its name; so does a place with no letter.
        assert_eq!(shown(b'M'), b'M');
        assert_eq!(letter_in_layout(b'E', |_| 0), b'E');
        // A US layout changes nothing.
        let us = |scan| super::LETTER_POSITIONS.iter().find(|(s, _)| *s == scan).map_or(0, |&(_, l)| u32::from(l));
        assert!(super::LETTER_POSITIONS.iter().all(|&(_, l)| letter_in_layout(l, us) == l));
    }

    #[test]
    fn every_control_has_a_key_of_its_own() {
        let mut keys: Vec<u8> = PadControl::ALL.iter().map(|&c| fallback_key(c)).collect();
        keys.sort_unstable();
        keys.dedup();

        assert_eq!(keys.len(), 24);
    }
}

#[cfg(test)]
mod pad_more_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn pad_more_every_control_has_its_documented_key_and_order() {
        assert_eq!(
            PadControl::ALL,
            &[
                PadControl::Menu,
                PadControl::View,
                PadControl::A,
                PadControl::B,
                PadControl::X,
                PadControl::Y,
                PadControl::Up,
                PadControl::Down,
                PadControl::Left,
                PadControl::Right,
                PadControl::LeftShoulder,
                PadControl::RightShoulder,
                PadControl::LeftStick,
                PadControl::RightStick,
                PadControl::LeftTrigger,
                PadControl::RightTrigger,
                PadControl::LeftStickUp,
                PadControl::LeftStickDown,
                PadControl::LeftStickLeft,
                PadControl::LeftStickRight,
                PadControl::RightStickUp,
                PadControl::RightStickDown,
                PadControl::RightStickLeft,
                PadControl::RightStickRight,
            ]
        );
        let want = [
            (PadControl::Menu, VK_ESCAPE),
            (PadControl::View, VK_TAB),
            (PadControl::A, VK_RETURN),
            (PadControl::B, VK_BACK),
            (PadControl::X, b'X'),
            (PadControl::Y, b'Y'),
            (PadControl::Up, VK_UP),
            (PadControl::Down, VK_DOWN),
            (PadControl::Left, VK_LEFT),
            (PadControl::Right, VK_RIGHT),
            (PadControl::LeftShoulder, b'Q'),
            (PadControl::RightShoulder, b'E'),
            (PadControl::LeftStick, b'F'),
            (PadControl::RightStick, b'H'),
            (PadControl::LeftTrigger, b'Z'),
            (PadControl::RightTrigger, b'C'),
            (PadControl::LeftStickUp, b'W'),
            (PadControl::LeftStickDown, b'S'),
            (PadControl::LeftStickLeft, b'A'),
            (PadControl::LeftStickRight, b'D'),
            (PadControl::RightStickUp, b'I'),
            (PadControl::RightStickDown, b'K'),
            (PadControl::RightStickLeft, b'J'),
            (PadControl::RightStickRight, b'L'),
        ];
        assert_eq!(want.len(), PadControl::ALL.len());
        for (control, key) in want {
            assert_eq!(fallback_key(control), key, "{control:?}");
        }
    }

    #[test]
    fn pad_more_letter_positions_are_unique_and_look_up_only_listed_letters() {
        let mut scans: Vec<u32> = LETTER_POSITIONS.iter().map(|&(scan, _)| scan).collect();
        let mut letters: Vec<u8> = LETTER_POSITIONS.iter().map(|&(_, letter)| letter).collect();
        assert_eq!(LETTER_POSITIONS.len(), 17);
        scans.sort_unstable();
        letters.sort_unstable();
        let (scan_count, letter_count) = (scans.len(), letters.len());
        scans.dedup();
        letters.dedup();
        assert_eq!((scans.len(), letters.len()), (scan_count, letter_count));
        for &(scan, letter) in &LETTER_POSITIONS {
            assert_eq!(letter_position(letter), Some(scan), "{letter}");
            assert!((b'A'..=b'Z').contains(&letter));
            assert!(!(b'0'..=b'9').contains(&letter));
        }
        for missing in [0, 1, b'0', b'M', b'N', b'O', b'P', b'V', b'B', 0xFF] {
            assert_eq!(letter_position(missing), None, "{missing}");
        }
    }

    #[test]
    fn pad_more_layout_swap_accepts_only_ascii_upper_and_passes_the_us_scan_code() {
        let seen = Cell::new(0);
        let letter = letter_in_layout(b'Q', |scan| {
            seen.set(scan);
            u32::from(b'A')
        });
        assert_eq!((seen.get(), letter), (0x10, b'A'));

        for (mapped, want) in [
            (0x40, b'Q'),
            (0x41, b'A'),
            (0x5A, b'Z'),
            (0x5B, b'Q'),
            (0x61, b'Q'),
            (0x100, b'Q'),
            (0, b'Q'),
        ] {
            assert_eq!(letter_in_layout(b'Q', |_| mapped), want, "{mapped:#x}");
        }
        let scanned = Cell::new(0);
        let untouched = letter_in_layout(b'M', |_| {
            scanned.set(scanned.get() + 1);
            u32::from(b'Z')
        });
        assert_eq!((untouched, scanned.get()), (b'M', 0));
    }
}
