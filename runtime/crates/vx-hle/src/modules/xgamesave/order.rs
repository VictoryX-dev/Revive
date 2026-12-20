//! Updates applied off the title's thread, in submission order
//! (`VICTORYX_SAVE_BACKGROUND=1`, off by default).
//!
//! Applying an update writes and flushes every changed blob and renames a
//! directory: tens of milliseconds on a fast disk, far more on a slow or
//! busy one, which the title's thread that submits it spends in the call
//! when it is applied there. With the switch the call is left pending and
//! the update applied on a thread of ours; its completion reaches the
//! title through the call's port as any other.
//!
//! Each update takes a ticket when it is submitted; tickets are applied in
//! their order, one at a time. Every other save access (a read, a listing,
//! a deletion, the quota) first waits until the updates submitted before
//! it are applied, so it sees exactly what it would have seen had they
//! been applied in the call. Nothing waits under the save lock.
//!
//! Ported from skuza-oss/vodka ad61e45 `xgamesave/order.rs`
//! (GPL-3.0-or-later), simplified: our pending calls run on their own
//! thread already (`xasync::pending_with`), so there is no drainer.

use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use super::HRESULT;

/// `VICTORYX_SAVE_BACKGROUND`: `1`, `on`, `true` or `yes`; read once.
pub(super) fn background() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORYX_SAVE_BACKGROUND")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
        if on {
            tracing::info!("game save: updates are applied in the background (VICTORYX_SAVE_BACKGROUND=1)");
        }
        on
    })
}

/// Tickets handed out and applied.
#[derive(Default)]
struct Count {
    issued: u64,
    applied: u64,
}

pub(super) struct Order {
    count: Mutex<Count>,
    changed: Condvar,
}

pub(super) static ORDER: Order = Order::new();

impl Order {
    const fn new() -> Self {
        Self { count: Mutex::new(Count { issued: 0, applied: 0 }), changed: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Count> {
        self.count.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A place in the order for an update being submitted now.
    pub(super) fn ticket(&'static self) -> Ticket {
        let mut count = self.lock();
        let number = count.issued;
        count.issued += 1;
        Ticket { order: self, number, done: false }
    }

    /// Waits until every update submitted so far is applied (at once when
    /// none is pending, as always without the switch).
    pub(super) fn wait_for_submitted(&self) {
        let count = self.lock();
        let through = count.issued;
        if count.applied >= through {
            return;
        }
        drop(self.changed.wait_while(count, |c| c.applied < through).unwrap_or_else(|e| e.into_inner()));
    }

    /// Waits for ticket `number`'s turn.
    fn wait_turn(&self, number: u64) {
        drop(self.changed.wait_while(self.lock(), |c| c.applied != number).unwrap_or_else(|e| e.into_inner()));
    }

    fn applied(&self) {
        self.lock().applied += 1;
        self.changed.notify_all();
    }
}

/// An update's place in the [`Order`]. Applied once ([`Ticket::apply`]);
/// dropped unapplied (the call refused), it still takes its turn, doing
/// nothing, so the ones after it are not held up.
pub(super) struct Ticket {
    order: &'static Order,
    number: u64,
    done: bool,
}

impl Ticket {
    /// Runs `apply` in this ticket's turn; says how long the update waited
    /// and took.
    pub(super) fn apply(mut self, apply: impl FnOnce() -> HRESULT) -> HRESULT {
        let submitted = std::time::Instant::now();
        self.order.wait_turn(self.number);
        let started = std::time::Instant::now();
        let hr = apply();
        self.done = true;
        self.order.applied();
        tracing::info!(
            waited_ms = format_args!("{:.1}", (started - submitted).as_secs_f64() * 1e3),
            ms = format_args!("{:.1}", started.elapsed().as_secs_f64() * 1e3),
            hr = format_args!("{hr:#x}"),
            "game save: update applied in the background"
        );
        hr
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if !self.done {
            self.order.wait_turn(self.number);
            self.order.applied();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    fn leaked() -> &'static Order {
        Box::leak(Box::new(Order::new()))
    }

    #[test]
    fn updates_are_applied_in_submission_order_whatever_thread_gets_there_first() {
        let order = leaked();
        let log = Arc::new(Mutex::new(Vec::new()));
        let tickets: Vec<Ticket> = (0..6).map(|_| order.ticket()).collect();
        let threads: Vec<_> = tickets
            .into_iter()
            .enumerate()
            .rev()
            .map(|(k, ticket)| {
                let log = Arc::clone(&log);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(5 * (6 - k as u64)));
                    ticket.apply(|| {
                        log.lock().unwrap().push(k);
                        0
                    })
                })
            })
            .collect();
        for t in threads {
            assert_eq!(t.join().unwrap(), 0);
        }
        assert_eq!(*log.lock().unwrap(), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn an_access_waits_for_the_updates_submitted_before_it_only() {
        let order = leaked();
        let applied = Arc::new(AtomicU64::new(0));
        let first = order.ticket();
        let worker = {
            let applied = Arc::clone(&applied);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                first.apply(|| {
                    applied.store(1, Ordering::SeqCst);
                    0
                })
            })
        };
        order.wait_for_submitted();
        assert_eq!(applied.load(Ordering::SeqCst), 1, "the read sees the update submitted before it");
        worker.join().unwrap();
        // None pending: at once.
        let started = std::time::Instant::now();
        order.wait_for_submitted();
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_refused_update_does_not_hold_up_the_ones_after_it() {
        let order = leaked();
        let refused = order.ticket();
        let next = order.ticket();
        drop(refused);
        assert_eq!(next.apply(|| 7), 7);
        order.wait_for_submitted();
        assert_eq!(order.lock().applied, 2);
    }
}
