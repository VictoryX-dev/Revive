use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

#[derive(Debug, PartialEq)]
enum Step {
    Slept { spins: u32, duration: Duration },
    Copied,
}

thread_local! {
    static PARK: Cell<bool> = const { Cell::new(false) };
    static SPINS: Cell<u32> = const { Cell::new(0) };
    static STEPS: RefCell<Option<Sender<(Step, Sender<()>)>>> = const { RefCell::new(None) };
}

// Only the instrumented reader pauses. Dropping the reply lets it continue.
fn pause_at(step: Step) {
    STEPS.with_borrow(|steps| {
        if let Some(steps) = steps {
            let (resume, wait) = channel();
            if steps.send((step, resume)).is_ok() {
                let _ = wait.recv();
            }
        }
    });
}

// VICTORYX_DESCRIPTOR_PARK for this test thread only.
pub(super) fn park_on() -> bool {
    PARK.get()
}

pub(super) fn spin_loop() {
    std::hint::spin_loop();
    SPINS.set(SPINS.get().saturating_add(1));
}

pub(super) fn sleep(duration: Duration) {
    std::thread::sleep(duration);
    pause_at(Step::Slept {
        spins: SPINS.replace(0),
        duration,
    });
}

pub(super) fn read_words<const N: usize>(handle: u64) -> [u32; N] {
    let words = super::read_words(handle);
    pause_at(Step::Copied);
    words
}

#[test]
fn contended_reader_retries_until_the_record_is_published() {
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let record = &raw mut slot.0;
    let handle = record as u64;
    let first = [1; 8];
    let last = [2; 8];

    std::thread::scope(|scope| {
        let (steps, events) = channel();
        let next = || {
            events
                .recv_timeout(Duration::from_secs(10))
                .expect("reader did not reach checkpoint")
        };
        let writer = super::writing(handle);
        // SAFETY: this aligned slot outlives the reader; it has not started yet.
        unsafe { (*record)[0] = first[0] };
        let reader = scope.spawn(move || {
            STEPS.set(Some(steps));
            super::read_record::<8>(handle)
        });

        let (step, resume) = next();
        assert_eq!(
            step,
            Step::Slept {
                spins: super::READ_SPINS,
                duration: Duration::from_millis(1)
            }
        );
        // SAFETY: the reader is paused after sleeping. Finish the partial record.
        unsafe { record.write(first) };
        drop(writer);
        drop(resume);

        // Other tests may briefly write a different slot in the same stripe.
        let resume = loop {
            let (step, resume) = next();
            if step == Step::Copied {
                break resume;
            }
        };
        let writer = super::writing(handle);
        // SAFETY: the reader copied the first record and is paused before validation.
        unsafe { record.write(last) };
        drop(writer);
        drop(events);
        drop(resume);
        assert_eq!(reader.join().unwrap(), last);
    });
}

#[test]
fn records_in_a_row_and_at_equal_offsets_apart_use_different_stripes() {
    let base = 0x7_0000_0000_u64;
    let row: std::collections::HashSet<usize> = (0..super::STRIPES as u64)
        .map(|k| super::stripe_index(base + 32 * k))
        .collect();
    assert_eq!(row.len(), super::STRIPES);
    // The same slot of the next 1024-slot block (32 KiB on) is in another stripe.
    let block = 32 * super::STRIPES as u64;
    assert_ne!(super::stripe_index(base), super::stripe_index(base + block));
    assert_ne!(
        super::stripe_index(base + 64),
        super::stripe_index(base + 64 + block)
    );
}

#[test]
fn only_the_last_writer_of_a_parked_stripe_clears_it_and_wakes() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let (parked, done) = (super::STRIPE_PARKED, super::STRIPE_DONE);
    let stripe = AtomicU64::new(parked | 2);
    assert!(!super::write_done(&stripe));
    assert_eq!(stripe.load(Ordering::Relaxed), done | parked | 1);
    assert!(super::write_done(&stripe));
    assert_eq!(stripe.load(Ordering::Relaxed), 2 * done);
    // Nobody parked (the switch off): nothing to wake, as before.
    let stripe = AtomicU64::new(1);
    assert!(!super::write_done(&stripe));
    assert_eq!(stripe.load(Ordering::Relaxed), done);
}

#[test]
fn parked_reader_reads_the_record_once_the_writer_wakes_it() {
    use std::sync::atomic::Ordering;
    use std::time::Instant;
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let record = &raw mut slot.0;
    let handle = record as u64;
    let stripe = super::stripe(handle);
    let first = [3; 8];

    std::thread::scope(|scope| {
        let writer = super::writing(handle);
        let reader = scope.spawn(move || {
            PARK.set(true);
            super::read_record::<8>(handle)
        });
        let until = Instant::now() + Duration::from_secs(10);
        while stripe.load(Ordering::Acquire) & super::STRIPE_PARKED == 0 {
            assert!(Instant::now() < until, "reader did not park");
            std::thread::yield_now();
        }
        // SAFETY: the reader keeps reading again while the write is under way.
        unsafe { record.write(first) };
        drop(writer);
        assert_eq!(reader.join().unwrap(), first);
    });
    assert_eq!(stripe.load(Ordering::Relaxed) & super::STRIPE_PARKED, 0);
}
