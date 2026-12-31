//! The bounced light fix: whether the clean-up keeps the first-lane read of the title's integer
//! divisions ([`super::bitcode::Module::keep_divide_estimates`]).
//!
//! The title divides by a constant-buffer value through a float estimate, reads the estimate's
//! first lane and corrects it in integers. The clean-up proves that read redundant (every lane
//! has the same value) and takes it away. On the cards of `bounced_light_cards.rs` the screen
//! probes' light then goes wrong: dark or blue walls, dark flickering shadows, ghosting. Why is
//! not known: the same division alone gives the same quotients there with and without the read.

use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    /// Tests: [`bounced_light_fix`] on this thread (`None`: as set).
    pub(crate) static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Tells the translator whether to apply the fix: known once the host device is made, before
/// the first translation.
pub fn set_bounced_light_fix(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

/// Whether [`set_bounced_light_fix`] turned it on.
pub fn bounced_light_fix() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    ON.load(Ordering::Relaxed)
}
