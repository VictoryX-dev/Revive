//! Which console the title runs on. Titles pick settings (resolution,
//! memory budgets) by it, so the user chooses; Series X unless told.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
    pub fn title_memory(self) -> (usize, usize) {
        match self {
            Console::SeriesX => (10 * GIB, 7 * GIB / 2),
            Console::SeriesS => (0, (7_776 << 20) + SERIES_S_EXTRA.load(Ordering::Relaxed)),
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

/// Title memory a patch of ours gave the Series S title beyond the console's
/// (its graphics heap made as large as on Series X, for FSR native).
static SERIES_S_EXTRA: AtomicUsize = AtomicUsize::new(0);

/// Adds `bytes` to the Series S title memory the title is told of, before
/// it starts.
pub fn add_series_s_title_memory(bytes: usize) {
    SERIES_S_EXTRA.fetch_add(bytes, Ordering::Relaxed);
}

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
    fn title_budgets_keep_the_console_split() {
        let (x_gpu, x_standard) = Console::SeriesX.title_memory();
        assert_eq!(x_gpu >> 20, 10_240);
        assert_eq!(x_standard >> 20, 3_584);
        assert_eq!((x_gpu + x_standard) >> 20, 13_824);
        assert_eq!(Console::SeriesS.title_memory(), (0, (7_776 << 20) + SERIES_S_EXTRA.load(Ordering::Relaxed)));
    }
}
