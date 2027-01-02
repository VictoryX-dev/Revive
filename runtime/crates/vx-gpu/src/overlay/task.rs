//! What the pipelines' progress panel says is being done: loading them from the cache, or compiling.
//! It goes by what was finished in the last few seconds, not since the batch began, so the heading
//! changes when the cached ones end and the compiles begin (and back).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// What was finished in this last stretch decides.
const WINDOW: Duration = Duration::from_secs(3);

/// The pipelines taken from the cache and those compiled so far, both only ever growing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Done {
    pub(crate) cached: u64,
    pub(crate) compiled: u64,
}

/// The task of one batch.
pub(crate) struct Task {
    /// When, and what was done by then, oldest first.
    samples: VecDeque<(Instant, Done)>,
    /// `None` until one was finished.
    loading: Option<bool>,
}

impl Task {
    pub(crate) const fn new() -> Self {
        Self { samples: VecDeque::new(), loading: None }
    }

    /// Whether the cached ones are being loaded at `now`, with `done` finished so far. The first
    /// ones finished decide at once; after that the other task must be two thirds of the stretch,
    /// so a mix does not flip the heading to and fro. With none finished (a slow compile) it stays.
    pub(crate) fn loading(&mut self, now: Instant, done: Done) -> bool {
        self.samples.push_back((now, done));
        // One sample as old as the window stays, so the stretch is never shorter than it.
        while self.samples.get(1).is_some_and(|&(at, _)| now.duration_since(at) >= WINDOW) {
            self.samples.pop_front();
        }
        let from = self.samples.front().map_or(done, |&(_, from)| from);
        let cached = done.cached.saturating_sub(from.cached);
        let compiled = done.compiled.saturating_sub(from.compiled);
        if cached + compiled > 0 {
            self.loading = Some(match self.loading {
                None => cached >= compiled,
                Some(true) => compiled < 2 * cached,
                Some(false) => cached >= 2 * compiled,
            });
        }
        self.loading.unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `seconds` of four samples each, adding `cached` and `compiled` at every one.
    fn run(task: &mut Task, now: &mut Instant, done: &mut Done, seconds: u32, cached: u64, compiled: u64) -> Vec<bool> {
        (0..seconds * 4)
            .map(|_| {
                *now += Duration::from_millis(250);
                done.cached += cached;
                done.compiled += compiled;
                task.loading(*now, *done)
            })
            .collect()
    }

    #[test]
    fn the_heading_follows_the_task_of_the_last_seconds() {
        let (mut task, mut now, mut done) = (Task::new(), Instant::now(), Done { cached: 500, compiled: 70 });
        assert!(!task.loading(now, done), "nothing finished in this batch yet");
        assert!(run(&mut task, &mut now, &mut done, 60, 200, 0).iter().all(|&l| l), "the cached ones from the first on");
        let compiles = run(&mut task, &mut now, &mut done, 10, 0, 2);
        assert!(!compiles[13], "compiling within the window, for all the thousands loaded before");
        assert_eq!(compiles.windows(2).filter(|w| w[0] != w[1]).count(), 1, "changed once");
        assert!(run(&mut task, &mut now, &mut done, 10, 200, 0)[13], "and back");
    }

    #[test]
    fn a_slow_compile_or_an_even_mix_changes_nothing() {
        let (mut task, mut now, mut done) = (Task::new(), Instant::now(), Done { cached: 0, compiled: 0 });
        task.loading(now, done);
        assert!(run(&mut task, &mut now, &mut done, 5, 0, 1).iter().all(|&l| !l));
        assert!(run(&mut task, &mut now, &mut done, 30, 0, 0).iter().all(|&l| !l), "none finished for long");
        assert!(run(&mut task, &mut now, &mut done, 30, 3, 2).iter().skip(1).all(|&l| !l), "a mix");
    }
}
