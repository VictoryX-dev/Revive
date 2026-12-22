//! What the library crates need to know about the app's standard output
//! relay (`revive-runtime`'s `pipe_relay.rs`).
//!
//! The app may put stdout and stderr behind pipes of its own, copied to the
//! originals by a thread. Two things then need the app's help, and both are
//! hooks it sets here; where nothing was set (tools, tests, the relay off or
//! not needed) they do nothing:
//!
//! * a child process must get the original handles, not the relay's pipe,
//!   or its output is lost once this process ends ([`give_originals`]);
//! * a deliberate end of the process (`std::process::exit`,
//!   `TerminateProcess`) must first let the relay copy what was just
//!   written ([`finish`]).

use std::sync::OnceLock;
use std::time::Duration;

/// How long [`finish`] waits at most for the relay to copy the rest.
pub const EXIT_WAIT: Duration = Duration::from_millis(250);

/// The original stdout and stderr handles (as addresses), where the app put
/// a relay in front of them.
static ORIGINALS: OnceLock<[Option<usize>; 2]> = OnceLock::new();

/// The app's relay ending (see [`finish`]).
static FINISH: OnceLock<fn(Duration)> = OnceLock::new();

/// Set by the app once its relay is in place: the original stdout and stderr
/// handles that it put a relay in front of (`None` for one left as it was),
/// and the function that ends the relay. Later calls change nothing.
pub fn set_relay(stdout: Option<usize>, stderr: Option<usize>, finish: fn(Duration)) {
    let _ = ORIGINALS.set([stdout, stderr]);
    let _ = FINISH.set(finish);
}

/// Before the process ends itself: lets the relay copy what was written so
/// far (waiting at most [`EXIT_WAIT`]) and points the standard handles back
/// at the originals. Safe to call more than once and from any thread; does
/// nothing without a relay.
pub fn finish() {
    if let Some(finish) = FINISH.get() {
        finish(EXIT_WAIT);
    }
}

/// Gives `command`'s child copies of the original stdout and stderr where the
/// app relays them, so the child writes straight to whoever reads ours and
/// keeps doing so after this process has ended. The others it inherits as
/// before. Without a relay this changes nothing.
pub fn give_originals(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::io::{BorrowedHandle, RawHandle};
        use std::process::Stdio;
        let Some([stdout, stderr]) = ORIGINALS.get().copied() else {
            return;
        };
        let copy = |handle: usize| {
            // SAFETY: an original standard handle; the app never closes it.
            unsafe { BorrowedHandle::borrow_raw(handle as RawHandle) }
                .try_clone_to_owned()
                .ok()
                .map(Stdio::from)
        };
        if let Some(out) = stdout.and_then(copy) {
            command.stdout(out);
        }
        if let Some(err) = stderr.and_then(copy) {
            command.stderr(err);
        }
    }
    #[cfg(not(windows))]
    let _ = command;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a relay (every test binary), both do nothing.
    #[test]
    fn without_a_relay_nothing_changes() {
        finish();
        let mut command = std::process::Command::new("x");
        give_originals(&mut command);
        assert!(ORIGINALS.get().is_none());
    }
}
