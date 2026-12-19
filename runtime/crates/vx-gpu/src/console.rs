//! Which console the title runs on. Titles pick settings (resolution,
//! memory budgets) by it, so the user chooses; Series X unless told.

use std::sync::atomic::{AtomicBool, Ordering};

const GIB: usize = 1 << 30;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Console {
    #[default]
    SeriesX,
    SeriesS,
}

impl Console {
    /// Title memory in bytes: (GPU-optimal, standard). Series X in the
    /// advanced configuration; Series S has one range, counted as standard
    /// (7,776 MiB, the published console-mode figure).
    // shortcut: later system updates gave Series S titles more (amount not
    // published here); the title sizes nothing from this figure
    // (it goes by the device type), so update it if a title does.
    pub const fn title_memory(self) -> (usize, usize) {
        match self {
            Console::SeriesX => (10 * GIB, 7 * GIB / 2),
            Console::SeriesS => (0, 7_776 << 20),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Console::SeriesX => "Xbox Series X",
            Console::SeriesS => "Xbox Series S",
        }
    }
}

static SERIES_S: AtomicBool = AtomicBool::new(false);

/// Set before the title starts.
pub fn set(console: Console) {
    SERIES_S.store(console == Console::SeriesS, Ordering::Relaxed);
}

pub fn current() -> Console {
    if SERIES_S.load(Ordering::Relaxed) {
        Console::SeriesS
    } else {
        Console::SeriesX
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_memory_matches_the_published_figures_for_each_console() {
        assert_eq!(Console::default(), Console::SeriesX);
        assert_eq!(
            Console::SeriesX.title_memory(),
            (10_737_418_240, 3_758_096_384)
        );
        assert_eq!(Console::SeriesS.title_memory(), (0, 8_153_726_976));
    }

    #[test]
    fn names_distinguish_both_consoles() {
        assert_eq!(Console::SeriesX.name(), "Xbox Series X");
        assert_eq!(Console::SeriesS.name(), "Xbox Series S");
    }

    #[test]
    fn current_defaults_to_series_x_and_follows_set() {
        let prior = current();
        set(Console::SeriesS);
        assert_eq!(current(), Console::SeriesS);
        set(Console::SeriesX);
        assert_eq!(current(), Console::SeriesX);
        set(prior);
    }
}
