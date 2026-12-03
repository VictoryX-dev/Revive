//! A refresh wave owned by one submission under the host submission lock.
//! Front textures and independent buffer copies use the same helpers. The
//! owner orders all effects on title memory and joins before GPU issue.

use super::{Batch, PREPARING};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
};
use std::time::{Duration, Instant};

pub(super) const MIN_COPIES: usize = 64;

pub(super) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PREP_PIPELINE") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PREP_PIPELINE"))
}

type Refresh = (Arc<crate::shadow::Shadow>, usize, usize);

struct Wave<F> {
    run: F,
    ready: Vec<OnceLock<()>>,
    priority: usize,
    next: AtomicUsize,
    left: AtomicUsize,
    done: OnceLock<()>,
    failed: AtomicBool,
}

impl<F: Fn(usize) + Send + Sync + 'static> Wave<F> {
    fn start(len: usize, priority: usize, run: F) -> (Arc<Self>, crate::shadow::WideDispatch) {
        let wave = Arc::new(Self {
            run,
            ready: (0..len).map(|_| OnceLock::new()).collect(),
            priority,
            next: AtomicUsize::new(0),
            left: AtomicUsize::new(len),
            done: OnceLock::new(),
            failed: AtomicBool::new(false),
        });
        let helper = Arc::downgrade(&wave);
        let dispatch = crate::shadow::wide_start(len.div_ceil(16), move || {
            if let Some(wave) = helper.upgrade() {
                wave.help_until(len);
            }
        });
        (wave, dispatch)
    }

    fn one(&self, index: usize) {
        let mut ran = false;
        self.ready[index].get_or_init(|| {
            ran = true;
            // A panic must still release any dependent wait. Finish the
            // wave under the submission lock before rejecting the submit.
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.run)(index))).is_err()
            {
                self.failed.store(true, Relaxed);
            }
        });
        if ran && self.left.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1 {
            let _ = self.done.set(());
        }
    }

    fn help_until(&self, end: usize) {
        // Textures are individually assigned so that one helper does not
        // hold a whole handful of expensive jobs before list prep can begin.
        let next_after = |from: usize| {
            let grain = if from < self.priority { 1 } else { 8 };
            (from + grain).min(end)
        };
        while let Ok(first) = self.next.fetch_update(Relaxed, Relaxed, |next| {
            (next < end).then(|| next_after(next))
        }) {
            for i in first..next_after(first) {
                self.one(i);
            }
        }
    }

    fn first(&self, end: usize) {
        self.help_until(end);
        for i in 0..end {
            self.one(i);
        }
    }

    fn join(&self) {
        // A short foreground stage need not leave a core idle at the join.
        if self.done.get().is_none() {
            self.help_until(self.ready.len());
            self.done.wait();
        }
    }
}

static WAVES: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const PLANS_CLOSED: usize = 5;
const CLOSE_NS: usize = 6;

pub(super) fn closed(elapsed: Duration) {
    WAVES[PLANS_CLOSED].fetch_add(1, Relaxed);
    WAVES[CLOSE_NS].fetch_add(elapsed.as_nanos() as u64, Relaxed);
}

pub(super) fn budget() {
    WAVES[3].fetch_add(1, Relaxed);
}

pub(super) fn compacted(refreshes: u64) {
    WAVES[4].fetch_add(refreshes, Relaxed);
}

type RefreshWave = Wave<Box<dyn Fn(usize) + Send + Sync>>;

pub(super) struct Pending {
    wave: Arc<RefreshWave>,
    dispatch: Option<crate::shadow::WideDispatch>,
    textures: usize,
    joined: bool,
    waited: Duration,
}

impl Pending {
    pub(super) fn start(
        spans: Vec<Refresh>,
        due: Vec<Arc<crate::texture::Staging>>,
        _count_known: bool,
    ) -> Self {
        let textures = due.len();
        let len = spans.len() + textures;
        let run: Box<dyn Fn(usize) + Send + Sync> = Box::new(move |index| {
            let Some(index) = index.checked_sub(textures) else {
                due[index].refresh();
                return;
            };
            let (shadow, from, to) = &spans[index];
            if shadow.nothing_new(*from, *to - *from) {
                #[cfg(feature = "diagnostics")]
                if _count_known {
                    super::FLUSHES[2].fetch_add(1, Relaxed);
                }
            } else {
                Batch::update_copy(shadow, *from, *to);
            }
        });
        let (wave, dispatch) = Wave::start(len, textures, run);
        Self {
            wave,
            dispatch: Some(dispatch),
            textures,
            joined: false,
            waited: Duration::ZERO,
        }
    }

    pub(super) fn finish_textures(&self) {
        self.wave.first(self.textures);
        self.check();
    }

    pub(super) fn ready(&self, index: usize) -> bool {
        self.wave.ready[index + self.textures].get().is_some()
    }

    pub(super) fn at(&mut self, index: usize) {
        let index = index + self.textures;
        if self.wave.ready[index].get().is_some() {
            return;
        }
        let before = Instant::now();
        self.wave.one(index);
        self.waited += before.elapsed();
    }

    pub(super) fn finish(mut self) {
        self.join();
        self.check();
    }

    fn check(&self) {
        if self.wave.failed.load(Relaxed) {
            super::fail(format_args!(
                "a submission's parallel buffer refresh panicked"
            ));
        }
    }

    fn join(&mut self) {
        if self.joined {
            return;
        }
        let _joining = crate::timeline::span("joining parallel buffer refreshes");
        let before = Instant::now();
        self.wave.join();
        drop(self.dispatch.take());
        self.waited += before.elapsed();
        self.joined = true;
        PREPARING[0].fetch_add(self.waited.as_micros() as u64, Relaxed);
        let ns = self.waited.as_nanos() as u64;
        #[cfg(feature = "diagnostics")]
        super::SPLIT[6].fetch_add(ns, Relaxed);
        WAVES[0].fetch_add(1, Relaxed);
        WAVES[1].fetch_add((self.wave.ready.len() - self.textures) as u64, Relaxed);
        WAVES[2].fetch_add(ns, Relaxed);
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.join();
    }
}

pub(super) fn line(frames: f64) {
    let [waves, copies, waited, budgets, skipped, closes, close_ns] =
        WAVES.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames);
    let enabled = on();
    if waves > 0.0 || closes > 0.0 || enabled || crate::switch::alternates("VICTORY_PREP_PIPELINE")
    {
        let mode = if enabled { "on" } else { "off" };
        tracing::info!(
            "parallel preparation per frame (VICTORY_PREP_PIPELINE): {mode} now, includes LIST_FOLD when on; {waves:.2} waves, {copies:.0} buffer refreshes, {:.3} ms at ordered joins, {budgets:.0} budget resets without a full join, {skipped:.0} refresh steps skipped by closed plans, {closes:.1} A2 Close plans, {:.3} ms added on closing threads",
            waited / 1e6,
            close_ns / 1e6,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Condvar, Mutex, mpsc};

    #[test]
    fn pending_copy_does_not_stop_independent_work_or_execute_twice() {
        const COPIES: usize = MIN_COPIES;
        let calls = Arc::new([const { AtomicUsize::new(0) }; COPIES]);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (started, running) = mpsc::channel();
        let (wave, _dispatch) = {
            let (calls, gate) = (calls.clone(), gate.clone());
            Wave::start(COPIES, 0, move |i| {
                calls[i].fetch_add(1, Relaxed);
                if i == 0 {
                    started.send(std::thread::current().id()).unwrap();
                    let open = gate.0.lock().unwrap();
                    let _until_open = gate
                        .1
                        .wait_timeout_while(open, Duration::from_secs(3), |open| !*open)
                        .unwrap();
                }
                if i == COPIES - 1 {
                    // A refresh can run wide_each for its own pages.
                    crate::shadow::wide_each(8, |_| {});
                }
            })
        };
        let worker = running.recv_timeout(Duration::from_secs(3));
        wave.one(COPIES - 1);
        assert!(wave.ready[COPIES - 1].get().is_some());
        let independent = wave.ready[0].get().is_none();
        *gate.0.lock().unwrap() = true;
        gate.1.notify_one();
        wave.join();
        assert_ne!(worker.unwrap(), std::thread::current().id());
        assert!(
            independent,
            "an unrelated copy completed while copy 0 was held"
        );
        assert!(!wave.failed.load(Relaxed));
        assert!(calls.iter().all(|n| n.load(Relaxed) == 1));
    }

    #[test]
    fn completed_work_does_not_wait_for_dispatches() {
        let held = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_gate = held.clone();
        let _occupy = crate::shadow::wide_start(usize::MAX, move || {
            let open = worker_gate.0.lock().unwrap();
            let (mut open, timeout) = worker_gate
                .1
                .wait_timeout_while(open, Duration::from_secs(2), |open| !*open)
                .unwrap();
            if timeout.timed_out() {
                *open = true;
            }
        });
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let (wave, dispatch) = Wave::start(MIN_COPIES, 0, move |_| {
            count.fetch_add(1, Relaxed);
        });
        wave.join();
        drop(dispatch);
        let mut open = held.0.lock().unwrap();
        assert!(
            !*open,
            "join waited for a worker that had not started this wave"
        );
        *open = true;
        held.1.notify_all();
        assert_eq!(calls.load(Relaxed), MIN_COPIES);
    }

    fn work_for(ns: u64) {
        let start = Instant::now();
        while start.elapsed().as_nanos() < u128::from(ns) {
            std::hint::spin_loop();
        }
    }

    #[test]
    #[ignore = "heavy-stand CPU cost probe: run alone under the machine lock"]
    fn heavy_stand_front_and_commit_cost() {
        use super::super::{AheadRefresh, ByCopy, Deferred, HostList, Step, fold};
        use crate::shadow::Shadow;
        use std::{hint::black_box, ptr};

        struct Front {
            batch: Batch,
            lists: Vec<Deferred>,
            textures: usize,
            spans: usize,
            first_span: usize,
        }

        // c3A 21:00:52: 15 large and three small fronts, 6,575 spans,
        // 383 textures and 210.6 translated lists. 28k deferred refreshes
        // comes from the adjacent boats sample used to size LIST_FOLD.
        // Each list has a budget note and one or two copy dependencies.
        // Three opaque callbacks force full joins and several lists miss
        // their coverage proof. These dependency positions are modeled.
        // The duration classes represent watch/guard lookup, copying
        // changed data, and texture staging.
        let mut fronts = Vec::new();
        let mut first_span = 0;
        for n in 0..18 {
            let spans = if n < 15 {
                436
            } else if n < 17 {
                12
            } else {
                11
            };
            let textures = 21 + usize::from(n < 5);
            let count = 11 + usize::from(n < 13);
            let mut lists: Vec<Deferred> = (0..count).map(|_| Deferred::default()).collect();
            let mut batch = Batch {
                front: true,
                ..Default::default()
            };
            for list in &mut lists {
                list.copies.push(Step::Budget(0, 4));
            }
            for span in 0..spans {
                let at = (1 + first_span + span) * 65536;
                let shadow = Shadow::unbacked(at as u64, ptr::null_mut(), 65536, false);
                let list = &mut lists[span % count];
                batch.ahead.insert(
                    Arc::as_ptr(&shadow) as usize,
                    AheadRefresh {
                        from: at,
                        to: at + 65536,
                        job: span,
                    },
                );
                for pass in 0..4 + usize::from(first_span + span < 1700) {
                    list.copies
                        .push(Step::Refresh(shadow.clone(), at + pass * 4096, 4096));
                }
            }
            if n % 6 == 0 {
                lists[count / 2]
                    .copies
                    .push(Step::Host(Box::new(|| {}), (0, 0)));
            }
            for (recording, list) in lists.iter_mut().enumerate() {
                let mut writes = Vec::new();
                for step in list.copies.iter().step_by(2) {
                    if let Step::Refresh(shadow, from, _) = step
                        && writes.iter().all(|(other, _)| !Arc::ptr_eq(shadow, other))
                    {
                        writes.push((shadow.clone(), *from));
                        if writes.len() == 2 {
                            break;
                        }
                    }
                }
                for (offset, (shadow, from)) in writes.into_iter().enumerate() {
                    let at = 1 + list.copies.len() * (offset + 1) / 3;
                    list.copies.insert(
                        at.min(list.copies.len()),
                        Step::GpuWrite(shadow.clone(), from, 4),
                    );
                    if offset == 0 && recording == 0 && n % 3 == 0 {
                        // The front lacks a range used after this declaration.
                        batch
                            .ahead
                            .get_mut(&(Arc::as_ptr(&shadow) as usize))
                            .unwrap()
                            .to = from + 4096;
                    }
                }
                list.fold = Some(fold::Fold::of(&list.copies, true));
            }
            fronts.push(Front {
                batch,
                lists,
                textures,
                spans,
                first_span,
            });
            first_span += spans;
        }
        assert_eq!(first_span, 6575);
        let source = Arc::new(vec![85u8; 65536]);
        let changed: Arc<Vec<_>> = Arc::new(
            (0..first_span.div_ceil(13))
                .map(|_| Mutex::new(vec![0u8; 65536]))
                .collect(),
        );
        let sample = |pipeline| {
            let start = Instant::now();
            let mut exposed = Duration::ZERO;
            let mut skipped = 0;
            for front in &fronts {
                let (n, texture_count, first_span) = (
                    front.spans + front.textures,
                    front.textures,
                    front.first_span,
                );
                let (source, changed) = (source.clone(), changed.clone());
                let refresh = move |i: usize| {
                    if let Some(span) = i.checked_sub(texture_count) {
                        let span = first_span + span;
                        if span % 13 == 0 {
                            let mut dst = changed[span / 13].lock().unwrap();
                            dst.copy_from_slice(&source);
                            black_box(&*dst);
                            work_for(13_000);
                        } else {
                            work_for(1800);
                        }
                    } else {
                        work_for(6000 + ((i * 13 + first_span) % 9) as u64 * 1000);
                    }
                };
                let mut running = None;
                let before = Instant::now();
                if pipeline && front.spans >= MIN_COPIES {
                    let (wave, dispatch) = Wave::start(n, texture_count, refresh);
                    wave.first(texture_count);
                    running = Some((wave, dispatch));
                } else {
                    crate::shadow::wide_each(n, refresh);
                }
                exposed += before.elapsed();
                let mut uncovered = ByCopy::default();
                for list in &front.lists {
                    let mut budget = [1u32; 5];
                    let walk = fold::commit_steps(list, &front.batch, pipeline);
                    #[cfg(feature = "diagnostics")]
                    {
                        skipped += walk.skipped().0;
                    }
                    for index in walk {
                        match &list.copies[index] {
                            Step::Refresh(shadow, from, len) => {
                                let key = Arc::as_ptr(shadow) as usize;
                                if !front.batch.covers(key, *from, *from + *len) {
                                    uncovered.insert(key, ());
                                }
                            }
                            Step::Host(..) => {
                                if let Some((wave, _dispatch)) = running.take() {
                                    let before = Instant::now();
                                    wave.join();
                                    exposed += before.elapsed();
                                }
                            }
                            Step::Budget(_, noted) => {
                                // SAFETY: these five words are local to the lane.
                                unsafe {
                                    HostList::reset_budget_notes(
                                        budget.as_mut_ptr() as usize,
                                        *noted,
                                    )
                                };
                                black_box(&budget);
                            }
                            Step::GpuWrite(shadow, ..) => {
                                let key = Arc::as_ptr(shadow) as usize;
                                if uncovered.remove(&key).is_some() {
                                    if let Some((wave, _dispatch)) = running.take() {
                                        let before = Instant::now();
                                        wave.join();
                                        exposed += before.elapsed();
                                    }
                                } else if let Some((wave, _)) = &running {
                                    let job = front.batch.ahead[&key].job + texture_count;
                                    if wave.ready[job].get().is_none() {
                                        let before = Instant::now();
                                        wave.one(job);
                                        exposed += before.elapsed();
                                    }
                                }
                            }
                            _ => unreachable!(),
                        }
                    }
                    // Preludes and other ordered list work, held constant.
                    work_for(17_000);
                }
                if let Some((wave, _dispatch)) = running {
                    let before = Instant::now();
                    wave.join();
                    exposed += before.elapsed();
                }
            }
            (start.elapsed(), exposed, skipped)
        };
        fn median(values: &mut [Duration]) -> Duration {
            values.sort_unstable();
            values[values.len() / 2]
        }
        let _ = sample(false);
        let (_, _, skipped) = sample(true);
        let mut elapsed = [Vec::new(), Vec::new()];
        let mut exposed = [Vec::new(), Vec::new()];
        for i in 0..25 {
            for mode in [i % 2, 1 - i % 2] {
                let (wall, wait, _) = sample(mode == 1);
                elapsed[mode].push(wall);
                exposed[mode].push(wait);
            }
        }
        eprintln!(
            "heavy-stand front + commit: 18 fronts, 6575 spans, 383 textures, 211 lists, 28000 refresh steps, {skipped} skipped; synchronous {:?} wall, {:?} exposed refresh; pipeline {:?} wall, {:?} exposed refresh",
            median(&mut elapsed[0]),
            median(&mut exposed[0]),
            median(&mut elapsed[1]),
            median(&mut exposed[1]),
        );
        eprintln!(
            "heavy-stand front + commit p90 wall: synchronous {:?}, pipeline {:?}",
            elapsed[0][22], elapsed[1][22]
        );
    }

    #[test]
    #[ignore = "D3D12 hardware fixture: VICTORY_REFRESH_FRONT=1"]
    fn hardware_refresh_wave_orders_title_writes_and_rereads_replayed_lists() {
        use crate::shadow::Shadow;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };

        const MEM_WRITE_WATCH: u32 = 0x20_0000;

        struct TitlePage(*mut u32);
        impl Drop for TitlePage {
            fn drop(&mut self) {
                // SAFETY: this test owns the full reservation.
                unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
            }
        }

        assert!(super::super::refresh_front(), "set VICTORY_REFRESH_FRONT=1");
        let _turn = crate::indirect::tests::warp_turn();
        let host = super::super::host().expect("D3D12 host");
        // SAFETY: this is a query on the live adapter.
        let desc = unsafe { host.adapter.as_ref().expect("DXGI adapter").GetDesc1() }
            .expect("adapter description");
        let family = String::from_utf16_lossy(&desc.Description);
        eprintln!("D3D12 adapter: {}", family.trim_end_matches('\0'));
        let word = size_of::<u32>();
        // SAFETY: a private reservation emulates title memory and gives
        // the second execution a real write-watch report.
        let title = TitlePage(unsafe {
            VirtualAlloc(
                std::ptr::null(),
                crate::watch::PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
            .cast()
        });
        assert!(!title.0.is_null());
        let mut replacement = Box::new(0u32);
        let replacement_ptr = std::ptr::from_mut(replacement.as_mut());
        let shadows: Vec<_> = (0..MIN_COPIES)
            .map(|i| Shadow::for_prep_test(title.0.wrapping_add(i) as usize, word))
            .collect();
        // A different physical copy of the first word, refreshed after the
        // recorded CPU copy. The GPU reads both copies on each execution.
        let after = Shadow::for_prep_test(title.0 as usize, word);
        let readback = host.read_back_buffer((2 * word) as u64).expect("readback");
        let alternating = crate::switch::alternates("VICTORY_PREP_PIPELINE");
        #[cfg(feature = "diagnostics")]
        if alternating {
            crate::ab::presented(|_, _, _| {});
            assert!(!on(), "the first phase is off");
        }
        let next_phase = || {
            #[cfg(feature = "diagnostics")]
            if alternating {
                let before = on();
                let deadline = Instant::now() + Duration::from_secs(5);
                while on() == before {
                    assert!(
                        Instant::now() < deadline,
                        "use a short A/B phase for the fixture"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                    crate::ab::presented(|_, _, _| {});
                }
            }
        };
        let close_mode = on();
        let close_count = WAVES[PLANS_CLOSED].load(Relaxed);
        let mut pre = crate::list::test_recorded_list(|list| {
            list.keep(&readback);
            assert!(list.budget().is_some(), "private indirect budget");
            for (i, shadow) in shadows.iter().enumerate() {
                list.defer_refresh(shadow, title.0.wrapping_add(i) as usize, word);
            }
            list.defer_gpu_write(&shadows[0], title.0 as usize, word);
            // SAFETY: the live readback is in COPY_DEST. The live source
            // buffer promotes from COMMON.
            unsafe {
                list.list
                    .CopyBufferRegion(&readback, 0, &shadows[0].buffer, 0, word as u64)
            };
        });
        assert_eq!(
            WAVES[PLANS_CLOSED].load(Relaxed) - close_count,
            u64::from(close_mode)
        );
        next_phase();
        let close_mode = on();
        let close_count = WAVES[PLANS_CLOSED].load(Relaxed);
        let mut post = crate::list::test_recorded_list(|list| {
            list.keep(&readback);
            list.defer_copy(title.0.cast(), replacement_ptr.cast(), word);
            list.defer_refresh(&after, title.0 as usize, word);
            // SAFETY: live resources as above, writing the second word.
            unsafe {
                list.list
                    .CopyBufferRegion(&readback, word as u64, &after.buffer, 0, word as u64)
            };
        });
        assert_eq!(
            WAVES[PLANS_CLOSED].load(Relaxed) - close_count,
            u64::from(close_mode)
        );
        let recordings = [pre.as_this(), post.as_this()];
        let waves_before = WAVES[0].load(Relaxed);
        let budgets_before = WAVES[3].load(Relaxed);
        for (n, (old, new)) in [(0x1234, 0xabcd), (0x5678, 0xef01)].into_iter().enumerate() {
            if n == 1 {
                next_phase();
            }
            let before_submit = WAVES[0].load(Relaxed);
            let pipeline = on();
            // SAFETY: both sources are live and no submit is in progress.
            unsafe {
                title.0.write_volatile(old);
                replacement_ptr.write_volatile(new);
            }
            crate::list::executed(&recordings);
            let (lists, order) = crate::list::detach(&recordings);
            host.execute_late(lists, order);
            super::super::settle_for_fence();
            assert_eq!(WAVES[0].load(Relaxed) - before_submit, u64::from(pipeline));
            let mut mapped = std::ptr::null_mut();
            // SAFETY: the fence settled the GPU. The two words were
            // written within the live readback mapping.
            unsafe {
                assert_eq!(title.0.read_volatile(), new);
                readback.Map(0, None, Some(&mut mapped)).expect("map");
                assert_eq!(
                    std::slice::from_raw_parts(mapped.cast::<u32>(), 2),
                    &[old, new]
                );
                readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            }
        }
        let waves = WAVES[0].load(Relaxed) - waves_before;
        assert_eq!(WAVES[3].load(Relaxed) - budgets_before, waves);
        if alternating {
            assert_eq!(waves, 1, "one execution in each phase");
            eprintln!("A/B replay used recordings closed in opposite phases");
        }
        eprintln!(
            "hardware fixture: 2 executions of the same lists, {waves} waves, title and readback bytes matched"
        );
    }
}
