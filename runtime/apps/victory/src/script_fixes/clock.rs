//! What a constant a script uses once an update stands for at the present frame rate (pure).
//!
//! The title runs every script once a frame, and its scripts were tuned at 30 frames a second:
//! "after 10 updates" is a third of a second there. At 30 frames a second every rule gives the
//! script's own constant.

/// A frame of the console, in seconds.
const CONSOLE_STEP: f64 = 1.0 / 30.0;
/// This near to the console's time the script's own constant stands.
const SAME: f64 = 0.01;
/// The frames the clock remembers: the longest wait of a row (500 updates, 16.7 s) up to 490
/// frames a second.
const FRAMES: usize = 8192;

/// How a constant follows the frame time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rule {
    /// A limit a counter of updates is compared with (`>=`, `>`): as many of the last frames as
    /// fill the same time. One slow frame is one long frame of the wait, not the end of it.
    Count,
    /// A count the script compares with `==`: as [`Rule::Count`], but it moves only when it is
    /// off by more than an eighth, so the counter does not step over it between two frames.
    Mark,
    /// Added or taken off in every update.
    Step,
    /// The share of the way to a target that every update goes.
    Share,
    /// A factor of every update.
    Power,
}

impl Rule {
    /// Whether `constant` makes sense for the rule.
    #[cfg(test)]
    pub(super) fn admits(self, constant: f32) -> bool {
        match self {
            Rule::Count | Rule::Mark => (1.0..=500.0).contains(&constant) && constant.fract() == 0.0,
            Rule::Step => constant.is_finite() && constant != 0.0,
            Rule::Share => constant > 0.0 && constant < 1.0,
            Rule::Power => constant.is_finite() && constant > 0.0,
        }
    }

    /// The 32 bits the script itself would load.
    pub(super) fn plain(self, constant: f32) -> u32 {
        match self {
            Rule::Count | Rule::Mark => constant as u32,
            Rule::Step | Rule::Share | Rule::Power => constant.to_bits(),
        }
    }

    /// The 32 bits to load in this frame; `before` are those of the last one.
    pub(super) fn bits(self, constant: f32, before: u32, clock: &Clock) -> u32 {
        let k = f64::from(constant);
        let count = || {
            let frames = clock.frames(k * CONSOLE_STEP);
            if (f64::from(frames) - k).abs() <= k * SAME { constant as u32 } else { frames }
        };
        let frames = clock.step / CONSOLE_STEP;
        let value = match self {
            Rule::Count => return count(),
            Rule::Mark => {
                let now = count();
                return if now.abs_diff(before) > before / 8 { now } else { before };
            }
            _ if (frames - 1.0).abs() <= SAME => k,
            Rule::Step => k * frames,
            Rule::Share => 1.0 - (1.0 - k).powf(frames),
            Rule::Power => k.powf(frames),
        };
        (value as f32).to_bits()
    }
}

/// The time of the last frames in which the scripts ran.
pub(super) struct Clock {
    /// When each frame ended, in seconds; a ring, the newest at `head`.
    ends: Vec<f64>,
    head: usize,
    step: f64,
}

impl Clock {
    /// Before the first frame: as if the title had run at 30 frames a second.
    pub(super) fn new() -> Self {
        let ends = (0..FRAMES).map(|i| (i as f64 - (FRAMES - 1) as f64) * CONSOLE_STEP).collect();
        Clock { ends, head: FRAMES - 1, step: CONSOLE_STEP }
    }

    /// A frame of `step` seconds. The title keeps its step between 1/3000 and 1/15 of a second;
    /// anything else is not a step and is left out.
    pub(super) fn add(&mut self, step: f32) {
        if !(step > 0.0 && step < 1.0) {
            return;
        }
        self.step = f64::from(step);
        let end = self.ends[self.head] + self.step;
        self.head = (self.head + 1) % FRAMES;
        self.ends[self.head] = end;
    }

    /// The time the last `count` frames took.
    fn time(&self, count: usize) -> f64 {
        self.ends[self.head] - self.ends[(self.head + FRAMES - count) % FRAMES]
    }

    /// How many of the last frames come nearest to `seconds`, at least one.
    fn frames(&self, seconds: f64) -> u32 {
        let enough = seconds - self.step / 2.0;
        let (mut low, mut high) = (1, FRAMES - 1);
        while low < high {
            let middle = (low + high) / 2;
            if self.time(middle) >= enough { high = middle } else { low = middle + 1 }
        }
        low as u32
    }
}
