//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once, and the title is kept at
//! its menu until the queue is empty ([`holding_input`]), with the count
//! across the top of the picture ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! By default, a graphics pipeline made before any draw asked for it is released as
//! soon as it is made ([`Pending::make`]): what its making leaves is its
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with. Set `keep_graphics_pipelines = on` or
//! `REVIVE_KEEP_GRAPHICS_PIPELINES=1` to retain those pipelines through first use.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]). With `REVIVE_DEFER_CACHED_COMPUTE=1`
//! and a supported title watchdog, an existing cached compute pipeline is
//! loaded on first dispatch. Newly compiled compute pipelines stay resident.
//!
//! By default the title is held until every listed and created pipeline is
//! made ([`hold_all_pipelines`], `REVIVE_HOLD_ALL_PIPELINES`). With it `0`,
//! the listed graphics pipelines no draw of an earlier run asked for are left
//! to their first draw, and with `REVIVE_WARM_BACKGROUND=auto` made for
//! their blobs in play, a few at a time ([`play_lane`]).
//!
//! A pipeline the title binds is asked for ahead of its draw ([`ask_ahead`],
//! `REVIVE_PIPELINE_ASK_AHEAD`): the workers start on it while the title
//! records the rest of its list.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use rustc_hash::{FxHashMap, FxHashSet};

#[cfg(all(windows, target_arch = "x86_64"))]
use crate::affinity;
use crate::overlay::task::{Done, Task};
use crate::overlay::time_left::{Shown, TimeLeft};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};
use super::split::{self, Step};

#[path = "make/prepare.rs"]
mod prepare;
pub use prepare::prepare_known;
#[path = "make/work.rs"]
mod work;

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Arc<GraphicsState>>,
    queue_state: AtomicU8,
    /// The worker making it now, as its index plus one; 0 while no worker
    /// is ([`Queue::pop`] sets it, the worker clears it when done): whose
    /// priority a thread that waits for it raises ([`boost_maker`]).
    maker: AtomicU32,
    made: OnceLock<Option<HostPipeline>>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// The title bound it ahead of its first draw ([`ask_ahead`]): kept once
    /// made, as if a draw had asked ([`Pending::needs_blob_only`],
    /// [`Pending::release_if_unasked`]), without counting as drawn.
    ahead: AtomicBool,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// Created by the title during its world's load (after the menu's hold,
    /// before the render phases): made and kept, since the world draws it
    /// within seconds ([`created`]).
    world: AtomicBool,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// A budgeted wait already dropped a draw or dispatch with this
    /// pipeline: never budget-drop it again (`ready` waits in full), so a
    /// one-time draw unknown to [`Pending::lasting`] can only be lost once
    /// per pipeline, not forever (#335).
    dropped_once: AtomicBool,
    /// A draw waited [`wait_most`] for it and gave it up: none waits for it
    /// again until it is made ([`wait_for`]).
    given_up: AtomicBool,
    /// Whether this pipeline's current queue membership is counted in [`HOLD_WAITING`].
    counts_for_hold: AtomicBool,
    /// Its share of the work before play ([`work`]), until it is made, and whether that was counted: once.
    work: AtomicU64,
    planned: AtomicBool,
    /// Handed to the lane made in play ([`defer_to_play`]): once.
    play_listed: AtomicBool,
    /// A worker took it from that lane ([`Queue::pop_play`]) and has not
    /// counted it off yet ([`left_worker`]).
    play_taken: AtomicBool,
    /// Foreseen from one drawn in an earlier run ([`Pending::foreseen`]): made
    /// while the title is held at its menu.
    foreseen: AtomicBool,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
    /// What its making took, where a draw or dispatch asked for it first
    /// (`super::split`).
    split: Mutex<Option<Box<split::Split>>>,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListedSkip {
    Ineligible,
    First,
    AlreadyWarmed,
}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Arc<GraphicsState>>) -> Pending {
        let key = {
            let described = graphics.as_deref().map_or("", GraphicsState::describe_cached);
            key_of_described(shaders.iter().map(|s| (s.stage, s.hash.as_str())), described)
        };
        Self::with_key(shaders, graphics, key)
    }

    pub(crate) fn new_described(
        shaders: Vec<Arc<Shader>>,
        graphics: Option<Arc<GraphicsState>>,
        described: &str,
    ) -> Pending {
        let key = key_of_described(shaders.iter().map(|s| (s.stage, s.hash.as_str())), described);
        Self::with_key(shaders, graphics, key)
    }

    fn with_key(shaders: Vec<Arc<Shader>>, graphics: Option<Arc<GraphicsState>>, key: String) -> Pending {
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            maker: AtomicU32::new(0),
            made: OnceLock::new(),
            key,
            asked: AtomicU64::new(u64::MAX),
            ahead: AtomicBool::new(false),
            warmed: AtomicBool::new(false),
            world: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_once: AtomicBool::new(false),
            given_up: AtomicBool::new(false),
            counts_for_hold: AtomicBool::new(false),
            work: AtomicU64::new(0),
            planned: AtomicBool::new(false),
            play_listed: AtomicBool::new(false),
            play_taken: AtomicBool::new(false),
            foreseen: AtomicBool::new(false),
            base: None,
            split: Mutex::new(None),
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        Pending {
            shaders: base.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            maker: AtomicU32::new(0),
            made: OnceLock::new(),
            key: quad_key(&base.key),
            asked: AtomicU64::new(u64::MAX),
            ahead: AtomicBool::new(false),
            warmed: AtomicBool::new(false),
            world: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_once: AtomicBool::new(false),
            given_up: AtomicBool::new(false),
            counts_for_hold: AtomicBool::new(false),
            work: AtomicU64::new(0),
            planned: AtomicBool::new(false),
            play_listed: AtomicBool::new(false),
            play_taken: AtomicBool::new(false),
            foreseen: AtomicBool::new(false),
            base: Some(base.clone()),
            split: Mutex::new(None),
        }
    }

    /// The pipeline the title is likely to create with the same shaders once
    /// it draws with this one ([`GraphicsState::foreseen`]).
    pub(super) fn foreseen(&self) -> Option<Pending> {
        if self.base.is_some() {
            return None;
        }
        let next = self.graphics.as_deref()?.foreseen()?;
        Some(Pending::new(self.shaders.clone(), Some(Arc::new(next))))
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Generated locally from the first 16 digest bytes for both regular
    /// and quad pipelines. Avoid cloning the hex string into lookup tables.
    fn packed_key(&self) -> [u8; 16] {
        super::manifest::hex16(self.key()).expect("generated pipeline key")
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(&self, worker_cpu: Option<usize>) {
        self.make_with(&self.shaders, worker_cpu, false);
    }

    /// [`Pending::make`] from `shaders`, its own or copies of them let go
    /// after it ([`Passing`]). In the lane made in play (`in_play_lane`,
    /// [`play_lane`]) one that cannot be made is not kept as the answer:
    /// nothing has asked for it, and memory short at that moment is no
    /// reason to lose its draws for the rest of the run.
    fn make_with(&self, shaders: &[Arc<Shader>], worker_cpu: Option<usize>, in_play_lane: bool) {
        if self.made.get().is_some() {
            return;
        }
        let making = split::Making::begin();
        // What a compile leaves for later runs waits until the pipeline is
        // published below, or until this returns.
        let unkept = super::blobs::Unkept::begin();
        // The driver's compiler crashed on this pipeline before: never made,
        // without waking a worker. Ported from RedHex, from eikkapine/jaxe
        // amd 09023980 (issue #208: amdxc64.dll+0x861b9f).
        if is_bad_key(&self.key) {
            SKIPPED_BAD.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(pipeline = %self.key, shaders = ?self.shaders, "pipeline: not made, the driver's compiler crashed on it before (REVIVE_WARM_BAD=0: the list is unread)");
            let _ = self.made.set(None);
            notify_done();
            return;
        }
        if let Some(why) = left_out(&self.shaders) {
            tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
            let _ = self.made.set(None);
            notify_done();
            return;
        }
        let host = || {
            // A released manifest hit skips this closure. A draw can ask
            // during lookup, so check urgency again just before host work.
            #[cfg(all(windows, target_arch = "x86_64"))]
            let _affinity = worker_cpu.and_then(|cpu| {
                affinity::pin(cpu, holding_input(), self.asked.load(Ordering::Relaxed))
            });
            match &self.base {
                None => HostPipeline::new(shaders, self.graphics.as_deref(), false),
                Some(base) => {
                    let made = HostPipeline::new(shaders, base.graphics.as_deref(), true);
                    if let Some(p) = &made {
                        tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                        #[cfg(feature = "diagnostics")]
                        crate::draw::quad_variant_made(p.quad_stage);
                    }
                    made
                }
            }
        };
        // A graphics pipeline nothing has asked for is made only for its
        // blob (released below), so not at all when its blob is there
        // already (`super::blobs::unless_on_disk`): at a start after the
        // first, the listed ones were all read and created from their blobs
        // and released again, 102,687 in 43 to 47 s of the menu's hold
        // (two runs: 17 GB of blobs read). A draw asking for it
        // since makes it now; one asking later finds it released.
        // Only defer a cached compute pipeline when dispatch is guaranteed to wait.
        // The heartbeat may not yet be installed when the first warm-up workers start.
        static DEFER_COMPUTE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
            std::env::var("REVIVE_DEFER_CACHED_COMPUTE").as_deref() == Ok("1")
        });
        // In resident mode an existing blob must still become a live D3D12
        // object during warmup, including for a quad-mask variant. Graphics
        // pipelines that draws asked for in earlier runs (`drawn-pipelines.txt`)
        // are also kept resident unless opted out or Windows commit headroom is low.
        let compute = self.computes();
        let defer_compute = compute && *DEFER_COMPUTE && HEARTBEAT.load(Ordering::Relaxed) != 0 && waits_for_all();
        let keep_drawn = !compute && keep_drawn_pipeline(&self.key);
        // A quad mask variant is kept once made, under a lower critical commit
        // guard (`QUAD_COMMIT_LOW`, 2 GiB pause / 3 GiB resume) than the full
        // drawn-pipeline set (4 GiB / 6 GiB): the runs list only a few hundred
        // (`super::created::note_quad`) and releasing them during transient
        // headroom dips causes visible ~0.5s base-pipeline fallbacks on dithered
        // foliage/clouds while workers rebuild them.
        let keep_quad = !compute && keeps_quad_variant(self.base.is_some(), QUAD_COMMIT_LOW.load(Ordering::Relaxed));
        // One the title created during its world's load (`REVIVE_KEEP_WORLD_LOAD`)
        // is made and kept too, as if a draw had asked for it, under the same
        // commit guard as the drawn ones and the quad mask variants.
        let world = !compute
            && kept_under_commit_guard(self.world.load(Ordering::Relaxed), DRAWN_COMMIT_LOW.load(Ordering::Relaxed));
        let keep_resident = (compute && !defer_compute) || keep_quad || keep_graphics_pipelines() || keep_drawn || world;
        let warming = self.needs_blob_only(keep_resident);
        // A pipeline made only for its blob, whose blob the warm manifest
        // names and is on disk, is passed over without being described
        // (`super::manifest`): no translation, no root signature. When
        // `REVIVE_WARM_FROM_BLOBS=1` asks to load existing blobs into the
        // driver's cache, do not skip via the manifest either.
        let skip_manifest = warming && !super::blobs::warm_from_blobs();
        let expected = if skip_manifest { super::manifest::expected(&self.key) } else { None };
        let decision = super::manifest::warm_decision(
            super::manifest::mode(),
            skip_manifest,
            expected.is_some(),
            expected.as_deref().is_some_and(super::blobs::on_disk),
        );
        let skip = decision == super::manifest::Warm::Skip;
        let warmed = warm_or_make(
            skip,
            || {
                forget_described();
                let (made, passed) = super::blobs::unless_on_disk(warming, host);
                let name = super::blobs::take_last_name();
                let checked = match (decision, expected.as_deref()) {
                    (super::manifest::Warm::Verify, Some(expected)) => {
                        super::manifest::verified(&self.key, expected, name.as_deref())
                    }
                    _ => true,
                };
                if made.is_some() || passed {
                    super::manifest::note(&self.key, name, super::samplers::take_run_own());
                } else if !checked {
                    super::manifest::forget(&self.key);
                }
                (made, passed)
            },
            || self.release_if_unasked(keep_resident),
            || {
                forget_described();
                let made = host();
                if made.is_some() {
                    let name = super::blobs::take_last_name();
                    super::manifest::note(&self.key, name, super::samplers::take_run_own());
                }
                made
            },
        );
        // Passed over and released: only now is it not made.
        let (passed_over, skipped) = passed_over_counted(skip, warmed.is_none());
        if passed_over {
            super::blobs::PASSED_OVER.fetch_add(1, Ordering::Relaxed);
        }
        if skipped {
            super::manifest::SKIPPED.fetch_add(1, Ordering::Relaxed);
        }
        let Some(made) = warmed else {
            notify_done();
            return;
        };
        // One that may be released has its blob kept before that: a draw that
        // asks right after the release makes it from there. (What is wanted
        // once stays so.)
        if !keep_resident && !self.wanted() {
            unkept.keep();
        }
        if (made.is_none() && !in_play_lane) || !self.release_if_unasked(keep_resident) {
            if world && made.is_some() {
                WORLD_LOAD_KEPT.fetch_add(1, Ordering::Relaxed);
            }
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            let prev = kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
            if (keep_drawn || keep_quad || world) && made.is_some() && (prev + 1).is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE) {
                refresh_drawn_commit_guard();
            }
            // Before it is seen made: the waiting thread reads it then.
            if self.asked.load(Ordering::Relaxed) != u64::MAX {
                *self.split.lock() = Some(Box::new(making.end()));
            }
            let _ = self.made.set(made);
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            drop(made);
        }
        notify_done();
        // The draws that waited go on now, before the blob is asked for,
        // compressed and queued.
        drop(unkept);
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Fast-skip a disk-warmed pipeline directly from `listed()` only if it has
    /// neither been asked for nor queued/started by a concurrent `created()`.
    /// Checking `queue_state == NOT_QUEUED` under `QUEUE` prevents clobbering a
    /// `QUEUED`/`MAKING` pipeline (which would leak `WAITING`/`HOLD_WAITING`).
    fn skip_if_unqueued(&self) -> ListedSkip {
        let _queue = QUEUE.lock();
        if self.wanted() || self.world.load(Ordering::Relaxed) || self.queue_state.load(Ordering::Relaxed) != NOT_QUEUED {
            return ListedSkip::Ineligible;
        }
        // A concurrent title creation can finish and release the same shared
        // job before the catalogue visits it. Bypass pretranslation in both
        // cases, but only the first transition contributes to global counts.
        if self.warmed.load(Ordering::Relaxed) {
            return ListedSkip::AlreadyWarmed;
        }
        self.warmed.store(true, Ordering::Release);
        ListedSkip::First
    }

    /// Leaves a disk-warmed pipeline available to be queued by its first
    /// draw. An ask racing the warmup observes this change under QUEUE, and
    /// so does a bind asking ahead ([`ask_ahead`]): either keeps it.
    pub(super) fn release_if_unasked(&self, keep_resident: bool) -> bool {
        if keep_resident {
            return false;
        }
        let _queue = QUEUE.lock();
        if self.wanted() {
            return false;
        }
        self.warmed.store(true, Ordering::Release);
        self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        true
    }

    pub(super) fn needs_blob_only(&self, keep_resident: bool) -> bool {
        !keep_resident && !self.wanted()
    }

    /// Whether a draw or dispatch asked for it ([`ready`]) or the title bound
    /// it ahead of its draw ([`ask_ahead`]).
    fn wanted(&self) -> bool {
        self.asked.load(Ordering::Relaxed) != u64::MAX || self.ahead.load(Ordering::Relaxed)
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }


    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake draws its characters' skin once, while it loads.
    fn lasting(&self) -> bool {
        self.computes()
            || self.shaders.iter().any(|s| {
                s.cull
                    || (s.is_shadow() && crate::cullfirst::shadow_wait())
                    || crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str())
            })
    }

    /// Its shaders with the title's names for them, from their containers
    /// (diagnostics).
    #[cfg(feature = "diagnostics")]
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and a preformatted `GraphicsState::describe()` string.
pub(crate) fn key_of_described<'a>(
    shaders: impl Iterator<Item = (&'a str, &'a str)>,
    described: &str,
) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(described.as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    let described = graphics.map_or("", GraphicsState::describe_cached);
    key_of_described(shaders, described)
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it (diagnostics).
#[cfg(feature = "diagnostics")]
fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock();
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

static KEEP_GRAPHICS_PIPELINES: OnceLock<bool> = OnceLock::new();

// The resident gameplay run reached about 65 GiB of process private commit.
// Warn about comparable workloads at startup without imposing a hard limit.
const STARTUP_COMMIT_HEADROOM_BYTES: u64 = 64 << 30;
const LOW_COMMIT_HEADROOM_BYTES: u64 = 8 << 30;
/// Pause retaining additional previously-drawn graphics pipelines once Windows
/// commit headroom drops below 4 GiB, and resume once headroom recovers to at
/// least 6 GiB (hysteresis prevents one transient world-load spike from
/// disabling retention permanently for the rest of the session).
const DRAWN_LOW_COMMIT_HEADROOM_BYTES: u64 = 4 << 30;
const DRAWN_RESUME_COMMIT_HEADROOM_BYTES: u64 = 6 << 30;
/// Quad-mask variants are only a few hundred PSOs; only pause their retention
/// if Windows commit headroom falls critically below 2 GiB (resuming at 3 GiB).
const QUAD_LOW_COMMIT_HEADROOM_BYTES: u64 = 2 << 30;
const QUAD_RESUME_COMMIT_HEADROOM_BYTES: u64 = 3 << 30;
const DRAWN_COMMIT_CHECK_STRIDE: u64 = 16;
const COMMIT_SAMPLE_INTERVAL: Duration = Duration::from_secs(30);

static DRAWN_COMMIT_LOW: AtomicBool = AtomicBool::new(false);
static QUAD_COMMIT_LOW: AtomicBool = AtomicBool::new(false);

fn parse_keep_drawn_pipelines(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

fn keep_drawn_pipelines_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        // The same reading as the preload run's own check (`preload_asked`),
        // so `REVIVE_PRELOAD=0 ` (cmd keeps the space) is a normal run here too.
        let preload = preload_asked(std::env::var("REVIVE_PRELOAD").ok().as_deref());
        !preload && parse_keep_drawn_pipelines(std::env::var("REVIVE_KEEP_DRAWN_PIPELINES").ok().as_deref())
    })
}

#[cfg(test)]
fn drawn_commit_headroom_low(headroom_bytes: u64) -> bool {
    headroom_bytes < DRAWN_LOW_COMMIT_HEADROOM_BYTES
}

fn next_commit_low(currently_low: bool, headroom_bytes: u64, pause_below: u64, resume_at: u64) -> bool {
    if currently_low {
        headroom_bytes < resume_at
    } else {
        headroom_bytes < pause_below
    }
}

fn refresh_drawn_commit_guard() {
    if let Some(commit) = SystemCommit::sample() {
        apply_drawn_commit_guard(&commit);
    }
}

fn apply_drawn_commit_guard(commit: &SystemCommit) {
    let headroom = commit.headroom();
    let prev_drawn = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
    let next_drawn = next_commit_low(
        prev_drawn,
        headroom,
        DRAWN_LOW_COMMIT_HEADROOM_BYTES,
        DRAWN_RESUME_COMMIT_HEADROOM_BYTES,
    );
    if next_drawn != prev_drawn
        && DRAWN_COMMIT_LOW
            .compare_exchange(prev_drawn, next_drawn, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        if next_drawn {
            tracing::warn!(
                used_mib = commit.used >> 20,
                limit_mib = commit.limit >> 20,
                headroom_mib = headroom >> 20,
                floor_mib = DRAWN_LOW_COMMIT_HEADROOM_BYTES >> 20,
                resume_mib = DRAWN_RESUME_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom fell below 4 GiB; pausing drawn-pipeline retention to avoid OOM"
            );
        } else {
            tracing::info!(
                used_mib = commit.used >> 20,
                limit_mib = commit.limit >> 20,
                headroom_mib = headroom >> 20,
                resume_mib = DRAWN_RESUME_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom recovered; resuming drawn-pipeline retention"
            );
        }
    }

    let prev_quad = QUAD_COMMIT_LOW.load(Ordering::Relaxed);
    let next_quad = next_commit_low(
        prev_quad,
        headroom,
        QUAD_LOW_COMMIT_HEADROOM_BYTES,
        QUAD_RESUME_COMMIT_HEADROOM_BYTES,
    );
    if next_quad != prev_quad
        && QUAD_COMMIT_LOW
            .compare_exchange(prev_quad, next_quad, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        if next_quad {
            tracing::warn!(
                used_mib = commit.used >> 20,
                limit_mib = commit.limit >> 20,
                headroom_mib = headroom >> 20,
                floor_mib = QUAD_LOW_COMMIT_HEADROOM_BYTES >> 20,
                resume_mib = QUAD_RESUME_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom fell critically below 2 GiB; pausing quad mask variant retention"
            );
        } else {
            tracing::info!(
                used_mib = commit.used >> 20,
                limit_mib = commit.limit >> 20,
                headroom_mib = headroom >> 20,
                resume_mib = QUAD_RESUME_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom recovered; resuming quad mask variant retention"
            );
        }
    }
}

fn drawn_set() -> &'static FxHashSet<String> {
    static DRAWN: OnceLock<FxHashSet<String>> = OnceLock::new();
    DRAWN.get_or_init(|| {
        refresh_drawn_commit_guard();
        let drawn: FxHashSet<String> = super::created::drawn().into_iter().collect();
        tracing::info!(
            count = drawn.len(),
            "pipelines: graphics pipelines draws asked for in earlier runs are kept resident (REVIVE_KEEP_DRAWN_PIPELINES=0 to disable)"
        );
        drawn
    })
}

fn drawn_before(key: &str) -> bool {
    drawn_set().contains(key)
}

/// The host pipeline [`Pending::make`] ends with for a pipeline, or `None`
/// if it was passed over for its blob and released ([`Pending::release_if_unasked`]).
///
/// `skip`: the warm manifest passes it over (`super::manifest::Warm::Skip`)
/// without describing it; otherwise `describe` makes it, loads it or passes
/// it over for its blob on disk (`super::blobs::unless_on_disk`), returning
/// what it made and whether it passed it over. Passed over either way, it is
/// released only if nothing asked for it meanwhile: the warming decision was
/// taken before (`Pending::needs_blob_only`), and a draw that asked since
/// then, under the queue's lock, makes `release` refuse, so the pipeline is
/// made here (`host`) rather than left unmade for a draw waiting for it.
fn warm_or_make<T>(
    skip: bool,
    describe: impl FnOnce() -> (Option<T>, bool),
    release: impl FnOnce() -> bool,
    host: impl FnOnce() -> Option<T>,
) -> Option<Option<T>> {
    let (made, passed) = if skip { (None, true) } else { describe() };
    if !passed {
        return Some(made);
    }
    if release() {
        return None;
    }
    Some(host())
}

/// Which counters a pipeline [`warm_or_make`] passed over adds to:
/// `super::blobs::PASSED_OVER`, and `super::manifest::SKIPPED` when the warm
/// manifest passed it over (`skip`). Neither unless it was `released`: one a
/// draw asked for meanwhile is made after all, and is counted as made.
fn passed_over_counted(skip: bool, released: bool) -> (bool, bool) {
    (released, released && skip)
}

/// Forgets what this thread's last description left for the warm manifest
/// (`super::blobs::take_last_name`, `super::samplers::take_run_own`), before
/// [`Pending::make`] describes a pipeline: what it notes is that pipeline's.
fn forget_described() {
    let _ = super::blobs::take_last_name();
    let _ = super::samplers::take_run_own();
}

/// Whether a quad mask variant is kept resident once made: yes, unless the
/// Windows commit headroom fell below the drawn-pipeline floor
/// ([`refresh_drawn_commit_guard`]), which pauses this retention as it does
/// the drawn pipelines'.
fn keeps_quad_variant(is_quad_variant: bool, commit_low: bool) -> bool {
    kept_under_commit_guard(is_quad_variant, commit_low)
}

/// Whether a pipeline `wanted` resident is kept: not while the Windows
/// commit headroom is below the drawn-pipeline floor
/// ([`refresh_drawn_commit_guard`]). The one guard of the quad mask variants
/// ([`keeps_quad_variant`]) and of the world's load (`REVIVE_KEEP_WORLD_LOAD`,
/// [`world_load_may_mark`]).
fn kept_under_commit_guard(wanted: bool, commit_low: bool) -> bool {
    wanted && !commit_low
}

fn keep_drawn_pipeline(key: &str) -> bool {
    keep_drawn_pipelines_enabled() && !DRAWN_COMMIT_LOW.load(Ordering::Relaxed) && drawn_before(key)
}

/// Sets the startup policy before any host pipelines are created.
pub fn configure_graphics_pipeline_residency(keep: bool) {
    if KEEP_GRAPHICS_PIPELINES.set(keep).is_ok() {
        tracing::info!(keep_graphics_pipelines = keep, "pipelines: graphics pipeline residency");
        if keep {
            if let Some(commit) = SystemCommit::sample() {
                commit.report(STARTUP_COMMIT_HEADROOM_BYTES, "startup");
            } else {
                tracing::warn!("resident graphics pipelines: could not read Windows system commit");
            }
        }
    }
}

fn keep_graphics_pipelines() -> bool {
    KEEP_GRAPHICS_PIPELINES.get().copied().unwrap_or(false)
}

struct SystemCommit {
    used: u64,
    limit: u64,
}

impl SystemCommit {
    /// Reads system commit charge and limit via `GlobalMemoryStatusEx` (~1 us)
    /// rather than `K32GetPerformanceInfo` (~4 ms walking every OS process,
    /// thread, and handle). Ported from `larpcity/larp` #6845 (GPL-3.0-or-later).
    fn sample() -> Option<Self> {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain POD struct filled by `GlobalMemoryStatusEx`.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: `m` is validly sized with `dwLength`.
        if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 || m.ullTotalPageFile == 0 {
            return None;
        }
        Some(Self {
            used: m.ullTotalPageFile.saturating_sub(m.ullAvailPageFile),
            limit: m.ullTotalPageFile,
        })
    }

    fn headroom(&self) -> u64 {
        self.limit.saturating_sub(self.used)
    }

    fn report(&self, threshold: u64, phase: &str) {
        let used_mib = self.used >> 20;
        let limit_mib = self.limit >> 20;
        let headroom_mib = self.headroom() >> 20;
        if self.headroom() < threshold {
            tracing::warn!(
                phase, used_mib, limit_mib, headroom_mib,
                warning_below_mib = threshold >> 20,
                "resident graphics pipelines: Windows commit headroom is low. Close other apps, check the Windows page file, or disable pipeline retention and restart."
            );
        } else {
            tracing::info!(phase, used_mib, limit_mib, headroom_mib, "resident graphics pipelines: Windows system commit");
        }
    }
}

/// Graphics pipelines kept for draws, including those retained at warmup, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);

/// Signalled whenever a worker has made a pipeline (only locks when waiters exist).
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
static DONE_WAITERS: AtomicUsize = AtomicUsize::new(0);

fn notify_done() {
    // Pair publication of made/warmed with the waiter's registration
    // and recheck. Either it observes completion or we observe the waiter.
    std::sync::atomic::fence(Ordering::SeqCst);
    if DONE_WAITERS.load(Ordering::SeqCst) != 0 {
        let (lock, done) = &DONE;
        let _held = lock.lock();
        done.notify_all();
    }
}

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet (all lanes).
static WAITING: AtomicU64 = AtomicU64::new(0);
/// Hold-tier pipelines queued and not made yet: by default every listed and
/// created one ([`hold_all_pipelines`]); with `REVIVE_HOLD_ALL_PIPELINES=0`
/// only compute, drawn, quad, world, foreseen and requested ones (all of them
/// still when no drawn set exists).
static HOLD_WAITING: AtomicU64 = AtomicU64::new(0);
/// Count of pipelines read from `created-pipelines.bin` at startup.
static LISTED_COUNT: AtomicU64 = AtomicU64::new(0);

/// Whether every listed and created pipeline is held for (made at the start,
/// before input), none left to its first draw ([`is_background_tier`]).
///
/// On by default: a graphics pipeline left to its first draw stands for its
/// whole compile on the title's thread, and in an area change the title asks
/// for several in a row (one run: 0.4 to 1.6 s frames at each, every one a
/// pipeline no earlier run had drawn). The cost is one long start after each
/// update that changes translation (every pipeline compiled once); later
/// starts pass the made ones over for their blobs (`super::manifest`).
/// `REVIVE_HOLD_ALL_PIPELINES=0` (or `REVIVE_LAZY_PIPELINES=1`) leaves
/// those no draw of an earlier run asked for to their first draw, as before.
///
/// Ported from skuza-oss/vodka (GPL-3.0-or-later): its `prepareMode` full,
/// lazy pipelines off unless `LARP_LAZY_PIPELINES` (larp-gpu
/// `pipeline/make.rs`, `preload_on_creation`).
fn hold_all_pipelines() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = hold_all_asked(
            std::env::var("REVIVE_PRELOAD").ok().as_deref(),
            std::env::var("REVIVE_HOLD_ALL_PIPELINES").ok().as_deref(),
            std::env::var("REVIVE_LAZY_PIPELINES").ok().as_deref(),
        );
        if on {
            tracing::info!(
                "pipelines (REVIVE_HOLD_ALL_PIPELINES): every listed and created pipeline is made at the start, \
                 none left to its first draw (a long first start after an update; 0 = lazy). \
                 Ported from skuza-oss/vodka (GPL-3.0-or-later)"
            );
        } else {
            tracing::info!(
                "pipelines (REVIVE_HOLD_ALL_PIPELINES=0): graphics pipelines no earlier run drew are left to their first draw"
            );
        }
        on
    })
}

/// [`hold_all_pipelines`] from the values of `REVIVE_PRELOAD`,
/// `REVIVE_HOLD_ALL_PIPELINES` and `REVIVE_LAZY_PIPELINES`: on for a
/// preload run; else as `REVIVE_HOLD_ALL_PIPELINES` says (`0`, `off`,
/// `false`, `no`: off; `1`, `on`, `true`, `yes`: on; case and surrounding
/// whitespace ignored, so `0 ` from cmd is off); else off only with
/// `REVIVE_LAZY_PIPELINES` on, its alias for the opt-out.
fn hold_all_asked(preload: Option<&str>, hold_all: Option<&str>, lazy: Option<&str>) -> bool {
    if preload_asked(preload) {
        return true;
    }
    match hold_all.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => false,
        Some("1" | "on" | "true" | "yes") => true,
        _ => !lazy.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")),
    }
}

/// When the non-drawn `background_tier` graphics pipelines are made
/// (`REVIVE_WARM_BACKGROUND`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WarmBackground {
    /// At their first draw.
    Lazy,
    /// All queued at the start, behind the hold tier.
    Eager,
    /// In play, a few at a time ([`play_lane`]).
    InPlay,
}

/// Parses `REVIVE_WARM_BACKGROUND`: opt-in (`1`, `on`, `true`, `yes`) to
/// eagerly warm non-drawn `background_tier` graphics pipelines after hold, or
/// `auto` to make them in play ([`play_lane`]).
fn parse_warm_background(value: Option<&str>) -> WarmBackground {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => WarmBackground::Eager,
        Some("auto") => WarmBackground::InPlay,
        _ => WarmBackground::Lazy,
    }
}

/// Whether non-drawn `background_tier` graphics pipelines are eagerly queued
/// for background warming (`REVIVE_WARM_BACKGROUND=1`). Only matters with
/// `REVIVE_HOLD_ALL_PIPELINES=0` ([`hold_all_pipelines`], on by default,
/// leaves no pipeline in the background tier). There, off by default once a
/// `drawn-pipelines.txt` history exists: ~90% of listed graphics pipelines are
/// never drawn in play, so leaving them lazy cuts cold/update builds 5-10x and
/// stops minutes of background compiling during gameplay; any unseen pipeline
/// needed later compiles on demand via [`ready`] and is recorded for the next run.
/// That first draw stands for the whole compile (594 to 1,249 ms for one new
/// effect in one log): `auto` makes them in play before it ([`play_lane`]).
fn warm_background() -> WarmBackground {
    static MODE: OnceLock<WarmBackground> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_warm_background(std::env::var("REVIVE_WARM_BACKGROUND").ok().as_deref());
        match mode {
            WarmBackground::Lazy => {}
            WarmBackground::Eager => tracing::info!(
                "pipelines (REVIVE_WARM_BACKGROUND): non-drawn background-tier pipelines are eagerly warmed in the background"
            ),
            WarmBackground::InPlay => tracing::info!(
                "pipelines (REVIVE_WARM_BACKGROUND=auto): non-drawn background-tier pipelines are made in play, a few at a time"
            ),
        }
        mode
    })
}

/// Whether `p` belongs in the low-priority background lane rather than holding
/// the menu or `wait_until_all_made`. None does by default
/// ([`hold_all_pipelines`]). With `REVIVE_HOLD_ALL_PIPELINES=0` (and no
/// `REVIVE_PRELOAD=1` or `keep_graphics_pipelines`), non-drawn graphics
/// pipelines do once a `drawn-pipelines.txt` history exists.
fn is_background_tier(p: &Pending, priority: u8) -> bool {
    if priority == REQUESTED
        || p.computes()
        || p.base.is_some()
        || p.world.load(Ordering::Relaxed)
        || p.foreseen.load(Ordering::Relaxed)
        || keep_graphics_pipelines()
        || hold_all_pipelines()
        || !keep_drawn_pipelines_enabled()
    {
        return false;
    }
    let drawn = drawn_set();
    !drawn.is_empty() && !drawn.contains(&p.key)
}

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    // This run's first ask of a graphics pipeline: how long it stands is
    // kept for the next start's order (`super::waited`).
    let mut first_wait = None;
    if p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    {
        if !p.computes() && super::waited::on() {
            first_wait = Some(Instant::now());
        }
        if let Some(base) = &p.base {
            // The next start makes the variant with its pipeline ([`listed`]).
            super::created::note_quad(&base.key);
        }
        if !p.computes() {
            // The next start keeps it resident once made ([`drawn_before`]).
            super::created::note_drawn(&p.key);
            if warm_background() == WarmBackground::InPlay && !PLAY_ENDED.load(Ordering::Relaxed) {
                DRAWN_NOW.lock().push(p.clone());
            }
        }
    }
    if p.made.get().is_none() {
        let live_wait = (!holding_input()).then(Instant::now);
        start(p, REQUESTED);
        if skips_unmade_geometry(p) {
            // `REVIVE_ASYNC_GEOMETRY`: drawn with nothing while it is made.
            note_geometry_left_out(frame);
            if let Some(began) = first_wait {
                super::waited::note(&p.key, began.elapsed());
            }
            return p.made.get()?.as_ref();
        }
        match budgeted_wait(
            p.lasting(),
            p.base.is_some(),
            p.dropped_once.load(Ordering::Relaxed),
            pipeline_wait_budget(),
            quad_variant_waits(),
        ) {
            BudgetedWait::SkipQuadVariant => {
                // `quad_mask` variant: `draw::State::quad_pipeline` seamlessly falls
                // back to the already-compiled `base` pipeline while workers compile
                // this variant in the background. Spend 0 ms of the frame's wait
                // budget so normal pipelines keep the full budget.
            }
            BudgetedWait::Wait(budget) => {
                wait_budgeted(p, frame, budget);
                if p.made.get().is_none() {
                    // This pipeline has now lost a draw to the budget once;
                    // the next ask waits in full (below), so an unknown
                    // one-time draw can only be lost once, never forever.
                    p.dropped_once.store(true, Ordering::Relaxed);
                }
            }
            BudgetedWait::DefaultPath => {
                if waits_for_all() {
                    wait_for(p, frame);
                } else {
                    wait(p, frame);
                    if p.made.get().is_none() && p.lasting() && p.asked.load(Ordering::Relaxed) == frame {
                        wait_lasting(p, frame);
                    }
                }
            }
        }
        if let Some(began) = live_wait {
            let waited = began.elapsed();
            if waited >= super::waited::LIVE_STALL {
                super::waited::note_live_stall(&p.key, waited);
            }
        }
    }
    if let Some(began) = first_wait {
        super::waited::note(&p.key, began.elapsed());
    }
    p.made.get()?.as_ref()
}

/// The title binds `p` for draws or dispatches to come (its list's
/// `set_pipeline`): if it is not made, it is asked for now, ahead of the
/// queued ones, so that the workers make it while the title records the rest
/// of its list, and the pipelines one list misses are made side by side
/// rather than one after another at their draws (one area change: two
/// compiles of 0.93 and 0.64 s in a row, a 1.6 s frame). Never waits, and
/// never makes a pipeline on the calling thread.
///
/// It is kept once made, as a draw's would be ([`Pending::wanted`]), but the
/// bind is no draw: `asked`, the drawn list (`super::created::note_drawn`)
/// and the first wait's time ([`ready`]) are left to the draw that comes.
/// A quad mask variant is left out: its draws go on with the base pipeline
/// while it is made. `REVIVE_PIPELINE_ASK_AHEAD=0` turns it off.
///
/// A draw then waits as before ([`ready`]); nothing is skipped or drawn
/// with another pipeline.
///
/// Only where the title's watchdog is fed ([`HEARTBEAT`], so every draw
/// waits for its pipeline however long, [`waits_for_all`]). Without it a
/// draw whose pipeline a worker is making waits only for what is left of its
/// frame's budget, and one not lasting is then left out, where a pipeline
/// nobody had taken yet was made whole on the draw's thread: asking ahead
/// would turn that full wait into a dropped draw. Read from the atomic, not
/// [`waits_for_all`], so its answer is not fixed before the heartbeat is
/// known.
pub(crate) fn ask_ahead(p: &Arc<Pending>) {
    if HEARTBEAT.load(Ordering::Relaxed) == 0 || !ask_ahead_on() {
        return;
    }
    ask_ahead_enabled(p, |p| {
        if boost_maker(p) {
            BOOSTS_AT_BIND.fetch_add(1, Ordering::Relaxed);
        }
        back_off_play();
    });
}

/// [`ask_ahead`] with the watchdog and early requests enabled.
fn ask_ahead_enabled(p: &Arc<Pending>, raise: impl FnOnce(&Pending)) {
    if p.made.get().is_some() || p.base.is_some() {
        return;
    }
    let state = p.queue_state.load(Ordering::Relaxed);
    if state == REQUESTED || (state == MAKING && p.ahead.load(Ordering::Relaxed)) {
        return;
    }
    // Marked under the queue's lock, where a worker that made it decides
    // whether to release it ([`Pending::release_if_unasked`]): one being made
    // only for its blob now is kept, one released already is asked for again.
    let state = {
        let _queue = QUEUE.lock();
        if p.ahead.load(Ordering::Relaxed) {
            return;
        }
        p.ahead.store(true, Ordering::Relaxed);
        p.queue_state.load(Ordering::Relaxed)
    };
    if state == MAKING {
        // A worker may have passed boost_on_pop before the bind. Raise it
        // after dropping QUEUE. Both paths use the same per-worker mark.
        raise(p);
    } else if ahead_starts(state) && workers() {
        ASKED_AHEAD.fetch_add(1, Ordering::Relaxed);
        start(p, REQUESTED);
    }
}

/// Whether [`ask_ahead`] puts a pipeline standing at `state` among those
/// asked for: only one not asked for and not being made.
fn ahead_starts(state: u8) -> bool {
    state < REQUESTED
}

/// Pipelines [`ask_ahead`] asked for.
static ASKED_AHEAD: AtomicU64 = AtomicU64::new(0);

/// Successful raises at bind time for work a worker had already taken.
static BOOSTS_AT_BIND: AtomicU64 = AtomicU64::new(0);

/// `REVIVE_PIPELINE_ASK_AHEAD`: on unless `0`, `off`, `false` or `no`.
fn ask_ahead_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_ask_ahead(std::env::var("REVIVE_PIPELINE_ASK_AHEAD").ok().as_deref());
        if on {
            tracing::info!(
                "pipelines (REVIVE_PIPELINE_ASK_AHEAD): a pipeline not made yet is asked for when the title binds it, ahead of its draw"
            );
        }
        on
    })
}

fn parse_ask_ahead(value: Option<&str>) -> bool {
    !matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// `REVIVE_ASYNC_GEOMETRY=1` (off by default; IT LOWERS THE PICTURE): a
/// draw in play whose pipeline is not made yet is left out rather than
/// waited for ([`ready`]), if the pipeline draws depth-tested to colour
/// targets (`GraphicsState::draws_depth_tested_colour`: world geometry and
/// its materials) and what it draws does not last ([`Pending::lasting`]: no
/// dispatch, culling or bake). Its workers make it meanwhile, as asked for.
///
/// Every such first draw then shows nothing for the frames the making
/// takes: geometry pops in, the temporal filter's history holds the gap for
/// a few frames, and what the title carries over from it can stay wrong. The
/// console waits; so does ReVIve without this, and its variant prediction
/// already makes the measured first-draw freezes go. For remaining freezes
/// on a cold cache, and for the user to choose, never as a default.
/// Shadow and other depth-only passes, screen passes and effects still wait:
/// a shadow cascade cached with casters left out stays so for its lifetime.
///
/// After skuza-oss/vodka 6ac2444 (GPL-3.0-or-later), its asynchronous
/// geometry (`is_async_geometry`, where its own default skips the wait).
fn async_geometry() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("REVIVE_ASYNC_GEOMETRY").as_deref().map(str::trim) == Ok("1");
        if on {
            tracing::warn!(
                "pipelines (REVIVE_ASYNC_GEOMETRY): draws of world geometry whose pipeline is still being made are \
                 left out in play; the picture differs from the console's in those frames"
            );
        }
        on
    })
}

/// Whether [`ready`] leaves out a draw with `p` while `p` is made
/// ([`async_geometry`]).
fn skips_unmade_geometry(p: &Pending) -> bool {
    async_geometry()
        && geometry_left_out(
            holding_input(),
            p.base.is_some(),
            p.lasting(),
            p.graphics.as_deref().is_some_and(GraphicsState::draws_depth_tested_colour),
        )
}

/// [`skips_unmade_geometry`] with the switch on: in play, not a quad mask
/// variant (those draw with their base pipeline meanwhile), not lasting,
/// depth-tested colour.
fn geometry_left_out(holding: bool, quad_variant: bool, lasting: bool, depth_tested_colour: bool) -> bool {
    !holding && !quad_variant && !lasting && depth_tested_colour
}

/// Draws left out by [`async_geometry`]: in all, and in the frame being
/// counted (its number and count), said a line per frame for the first
/// [`GEOMETRY_FRAMES_SAID`] frames that had any.
static GEOMETRY_LEFT_OUT: AtomicU64 = AtomicU64::new(0);
static GEOMETRY_FRAME: Mutex<(u64, u64, u64)> = Mutex::new((u64::MAX, 0, 0));
const GEOMETRY_FRAMES_SAID: u64 = 400;

fn note_geometry_left_out(frame: u64) {
    let total = GEOMETRY_LEFT_OUT.fetch_add(1, Ordering::Relaxed) + 1;
    let mut counted = GEOMETRY_FRAME.lock();
    let (at, count, said) = &mut *counted;
    if *at == frame {
        *count += 1;
        return;
    }
    if *count != 0 && *said < GEOMETRY_FRAMES_SAID {
        *said += 1;
        tracing::info!(
            frame = *at,
            draws = *count,
            total = total - 1,
            "pipelines: draws of geometry left out while their pipelines are made (REVIVE_ASYNC_GEOMETRY)"
        );
    }
    (*at, *count) = (frame, 1);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetedWait {
    SkipQuadVariant,
    Wait(Duration),
    DefaultPath,
}

/// A quad mask variant that is not lasting is never waited for unless
/// `REVIVE_QUAD_VARIANT_WAIT=1` ([`quad_variant_waits`]), with or without a
/// wait budget: its draw has the base pipeline meanwhile
/// (`draw::State::quad_pipeline`). A lasting one (its pixel program bakes
/// into a target kept across frames) keeps the default wait: drawn whole
/// there, the pixels the mask leaves out would stay.
fn budgeted_wait(
    lasting: bool,
    is_quad_variant: bool,
    dropped_once: bool,
    budget: Option<Duration>,
    quad_variant_waits: bool,
) -> BudgetedWait {
    if lasting {
        return BudgetedWait::DefaultPath;
    }
    if is_quad_variant && !quad_variant_waits {
        return BudgetedWait::SkipQuadVariant;
    }
    match budget {
        Some(_) if !lasting && is_quad_variant => BudgetedWait::SkipQuadVariant,
        Some(d) if !lasting && !dropped_once => BudgetedWait::Wait(d),
        _ => BudgetedWait::DefaultPath,
    }
}

/// Whether a draw waits for its quad mask variant (`Pending::quad_of`)
/// being made, `REVIVE_QUAD_VARIANT_WAIT=1` (the earlier behaviour). By
/// default it does not: a variant not made yet is made on the thread that
/// waits for it, the title's, a graphics compile of up to 2.7 s in one run
/// at sea with the whole frame held. Drawn with its base pipeline meanwhile,
/// the draw covers the pixels the mask would leave out, for the frames until
/// the workers have made the variant.
fn quad_variant_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("REVIVE_QUAD_VARIANT_WAIT").as_deref() == Ok("1");
        if on {
            tracing::info!("pipelines: draws wait for their quad mask variant being made (REVIVE_QUAD_VARIANT_WAIT)");
        }
        on
    })
}

fn parse_wait_budget(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// Opt-in per-frame wait budget (`REVIVE_PIPELINE_WAIT_MS=<ms>`) for
/// non-lasting graphics pipelines. Unset or 0 keeps the default wait path.
fn pipeline_wait_budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let budget = parse_wait_budget(std::env::var("REVIVE_PIPELINE_WAIT_MS").ok().as_deref());
        if let Some(d) = budget {
            tracing::info!(
                budget_ms = d.as_millis() as u64,
                "pipelines: graphics pipelines use opt-in per-frame wait budget (REVIVE_PIPELINE_WAIT_MS)"
            );
        }
        budget
    })
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`vx_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`REVIVE_D3D12_GBV` with the debug layer; [`crate::host::d3d12_gbv_on`]). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    crate::host::d3d12_gbv_on()
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Every microsecond a title thread spent in a pipeline wait scope, sampled
/// or not, including time in a compile past the frame's budget. Sequential
/// waits for one draw add up; the scopes do not nest.
static BLOCKED_US: AtomicU64 = AtomicU64::new(0);

/// [`BLOCKED_US`]: microseconds since the start (`crate::framerec`).
pub(crate) fn blocked_us_total() -> u64 {
    BLOCKED_US.load(Ordering::Relaxed)
}

/// [`BLOCKED_US`] in ms, for the log.
fn blocked_ms() -> f64 {
    BLOCKED_US.load(Ordering::Relaxed) as f64 / 1e3
}

/// `REVIVE_PIPELINE_WAIT_MOST_S`, off by default: the longest a draw waits
/// in [`wait_for`] for a pipeline another thread makes. The title's watchdog
/// is fed during that wait however long it is, so a compile the driver never
/// ends holds the title for good instead of having it ended after 30 s; with
/// this set the title goes on without that pipeline's draws until it is made.
/// Never for one whose loss would last ([`Pending::lasting`]: compute, the
/// culling and the baking programs), which is waited for as without it.
/// Ported from Darner and Tequila by way of Xiaohu 4.1.0's
/// `XIAOHU_PIPELINE_WAIT_MOST_S` (all GPL-3.0-or-later), which gives those up
/// too.
fn wait_most() -> Option<Duration> {
    static MOST: OnceLock<Option<Duration>> = OnceLock::new();
    *MOST.get_or_init(|| {
        let most = parse_wait_most(std::env::var("REVIVE_PIPELINE_WAIT_MOST_S").ok().as_deref());
        if let Some(most) = most {
            tracing::info!(
                s = most.as_secs(),
                "pipelines: draws wait no longer than this for a pipeline the driver does not finish \
                 (REVIVE_PIPELINE_WAIT_MOST_S); compute, culling and baking still wait until it is made"
            );
        }
        most
    })
}

/// [`wait_most`] from its variable: a minute for an on word, else its
/// seconds, from 20 (the slowest compile seen took 14 s) to 600. Off if
/// unset, 0 or anything else.
fn parse_wait_most(value: Option<&str>) -> Option<Duration> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(Duration::from_secs(60)),
        s => s.parse::<u64>().ok().filter(|&s| s != 0).map(|s| Duration::from_secs(s.clamp(20, 600))),
    }
}

/// Whether a wait of `waited` for a pipeline is given up ([`wait_most`]).
fn gives_up(lasting: bool, waited: Duration, most: Option<Duration>) -> bool {
    !lasting && most.is_some_and(|most| waited >= most)
}

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// With `REVIVE_PIPELINE_WAIT_MOST_S` it can end with `p` not made
/// ([`wait_most`]), and from then on does so at once.
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
fn wait_for(p: &Arc<Pending>, frame: u64) {
    if p.given_up.load(Ordering::Relaxed) {
        return;
    }
    let _zone = vx_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock();
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    let here = claim(p);
    if here {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p);
    } else {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        // A worker took it ([`claim`] saw it taken, and [`Queue::pop`] set
        // its maker under the same lock): it runs below normal, this thread
        // does not, so it is raised for as long as it makes it.
        boost_maker(p);
        struct WaitGuard;
        impl Drop for WaitGuard {
            fn drop(&mut self) {
                DONE_WAITERS.fetch_sub(1, Ordering::SeqCst);
            }
        }
        back_off_play();
        DONE_WAITERS.fetch_add(1, Ordering::SeqCst);
        let _wg = WaitGuard;
        let (lock, done) = &DONE;
        let mut held = lock.lock();
        let mut said = Duration::from_secs(60);
        while p.made.get().is_none() {
            let _ = done.wait_for(&mut held, Duration::from_secs(1));
            if p.made.get().is_none() && gives_up(p.lasting(), started.elapsed(), wait_most()) {
                p.given_up.store(true, Ordering::Relaxed);
                tracing::error!(
                    s = started.elapsed().as_secs(),
                    pso = %p.key(),
                    shaders = ?p.shaders,
                    "pipeline: the driver has not finished it in all this time, its draws are left out until it has \
                     (REVIVE_PIPELINE_WAIT_MOST_S)"
                );
                break;
            }
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    BLOCKED_US.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
    say_split(p, started, waited, frame, WaitKind::Full);
    if !holding_input() {
        note_wait_read(p, waited);
    }
    if long_in_play(waited, holding_input()) {
        // Said for the first 16 and then at each power of two: which pipeline
        // a frame of the world stood for, and whether this thread made it.
        static SAID: AtomicU64 = AtomicU64::new(0);
        let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if nth <= 16 || nth.is_power_of_two() {
            let (from_blob, compiled) = super::blobs::in_play_counts();
            tracing::info!(
                ms = waited.as_millis() as u64,
                made_by_this_thread = here,
                compute = p.computes(),
                lasting = p.lasting(),
                shaders = ?p.shaders,
                nth,
                frame,
                pso = %p.key(),
                quad = p.base.is_some(),
                base_pso = p.base.as_ref().map(|base| base.key()),
                created_in_play = from_blob.n + compiled.n,
                created_in_play_from_blob = from_blob.n,
                from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
                from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
                created_in_play_compiled = compiled.n,
                compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
                compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
                blocked_ms_total = format_args!("{:.3}", blocked_ms()),
                "pipeline: a draw or dispatch waited for its pipeline in play"
            );
        }
    }
    let mut episode = EPISODE.lock();
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A wait for a pipeline long enough to be seen as a hitch.
const LONG_WAIT: Duration = Duration::from_millis(250);

/// Ordinary launches report only full waits. Card timing also attributes
/// shorter waits and those spent against a frame budget ([`BLOCKED_US`]).
const SPLIT_WAIT: Duration = Duration::from_millis(50);
const PROBE_SPLIT_WAIT: Duration = Duration::from_millis(2);

#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitKind {
    Full,
    Budgeted,
}

#[derive(Debug, PartialEq, Eq)]
enum SplitLog {
    Normal,
    Probe,
}

fn split_log(kind: WaitKind, waited: Duration, holding: bool, times: bool) -> Option<SplitLog> {
    if holding {
        None
    } else if kind == WaitKind::Full && waited >= SPLIT_WAIT {
        Some(SplitLog::Normal)
    } else if times && waited >= PROBE_SPLIT_WAIT {
        Some(SplitLog::Probe)
    } else {
        None
    }
}

/// Each wait in play ([`wait_for`]): how long it was and how much of its
/// pipeline's making read the blob from disk (`Step::Read`), in µs; `None`
/// for a wait with no times of its making. At most [`WAIT_READS_KEPT`].
static WAIT_READS: Mutex<Vec<Option<(u32, u32)>>> = Mutex::new(Vec::new());
const WAIT_READS_KEPT: usize = 1 << 16;

/// Notes the blob read's part of a wait in play ([`say_wait_reads`]).
fn note_wait_read(p: &Pending, waited: Duration) {
    let us = |d: Duration| u32::try_from(d.as_micros()).unwrap_or(u32::MAX);
    let read = p.split.lock().as_deref().map(|split| split.of(Step::Read));
    let mut reads = WAIT_READS.lock();
    if reads.len() < WAIT_READS_KEPT {
        reads.push(read.map(|read| (us(waited), us(read))));
    }
}

/// What the blob reads were of the waits in play ([`wait_reads`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct WaitReads {
    waits: usize,
    /// Of them, those with no times of their making.
    untimed: usize,
    /// Of the timed ones: the read's ms at the median and at 95%, the read's
    /// share of the wait at the median and at 95%, and how many read for a
    /// millisecond or more.
    read_ms: [f64; 2],
    share: [f64; 2],
    over_1_ms: usize,
}

fn wait_reads(samples: &[Option<(u32, u32)>]) -> WaitReads {
    let timed: Vec<(u32, u32)> = samples.iter().flatten().copied().collect();
    let at = |sorted: &[f64], q: f64| {
        sorted.get(((sorted.len() as f64 - 1.0) * q).round() as usize).copied().unwrap_or(0.0)
    };
    let mut read_ms: Vec<f64> = timed.iter().map(|&(_, read)| f64::from(read) / 1e3).collect();
    let mut share: Vec<f64> =
        timed.iter().map(|&(waited, read)| if waited == 0 { 0.0 } else { (f64::from(read) / f64::from(waited)).min(1.0) }).collect();
    read_ms.sort_by(f64::total_cmp);
    share.sort_by(f64::total_cmp);
    WaitReads {
        waits: samples.len(),
        untimed: samples.len() - timed.len(),
        read_ms: [at(&read_ms, 0.5), at(&read_ms, 0.95)],
        share: [at(&share, 0.5), at(&share, 0.95)],
        over_1_ms: timed.iter().filter(|&&(_, read)| read >= 1_000).count(),
    }
}

/// At the end of a run: how much of the waits for pipelines in play was the
/// read of their blobs from disk, one file each. If it is a millisecond or
/// more at 95%, packing the blobs into one file (as larp-more-better does,
/// a GPL-3.0-or-later fork) is worth its format; if not, it is not.
pub(super) fn say_wait_reads() {
    let reads = wait_reads(&WAIT_READS.lock());
    if reads.waits == 0 {
        return;
    }
    tracing::info!(
        waits = reads.waits,
        untimed = reads.untimed,
        read_ms_p50 = format_args!("{:.2}", reads.read_ms[0]),
        read_ms_p95 = format_args!("{:.2}", reads.read_ms[1]),
        read_share_p50 = format_args!("{:.3}", reads.share[0]),
        read_share_p95 = format_args!("{:.3}", reads.share[1]),
        read_over_1_ms = reads.over_1_ms,
        "pipeline waits in play: their blobs' reads from disk"
    );
}

/// The first 400 extra probe lines have their own allowance so they cannot
/// displace any of the first 400 full waits of 50 ms or more.
fn say_split(p: &Pending, started: Instant, waited: Duration, frame: u64, kind: WaitKind) {
    if waited < PROBE_SPLIT_WAIT {
        return;
    }
    static SAID: AtomicU64 = AtomicU64::new(0);
    static PROBE_SAID: AtomicU64 = AtomicU64::new(0);
    let times = crate::cardzones::times();
    let said = match split_log(kind, waited, holding_input(), times) {
        Some(SplitLog::Normal) => &SAID,
        Some(SplitLog::Probe) => &PROBE_SAID,
        None => return,
    };
    let nth = said.fetch_add(1, Ordering::Relaxed) + 1;
    if nth > 400 {
        return;
    }
    let shaders = split_shaders(p, times);
    // A worker can publish its times after a budgeted wait ended but before
    // we read them here. Do not attribute that work to the waiting thread.
    let split = p.split.lock().as_deref().copied();
    let Some(split) = split.filter(|s| s.ended <= started + waited) else {
        tracing::info!(
            ms = waited.as_millis() as u64,
            nth,
            frame,
            pso = %p.key(),
            shaders,
            "pipeline wait: no times of its making"
        );
        return;
    };
    let ms = |d: Duration| format!("{:.1}", d.as_secs_f64() * 1e3);
    let (queued, under_way, woken) = split::around(&split, started, started + waited);
    tracing::info!(
        ms = %ms(waited),
        before_it_began = %ms(queued),
        under_way_already = %ms(under_way),
        making = %ms(split.ended - split.began),
        translate = %ms(split.of(Step::Translate)),
        link = %ms(split.of(Step::Link)),
        root = %ms(split.of(Step::Root)),
        read = %ms(split.of(Step::Read)),
        driver = %ms(split.of(Step::Driver)),
        blob = %ms(split.of(Step::Blob)),
        other = %ms(split.other()),
        processor = %ms(split.processor),
        woken_after = %ms(woken),
        queued_others = waiting(),
        warmed = p.warmed.load(Ordering::Relaxed),
        world = p.world.load(Ordering::Relaxed),
        nth,
        frame,
        pso = %p.key(),
        shaders,
        "pipeline wait: where its time went"
    );
}

/// Shader's Debug implementation prints only the stage and hash.
fn split_shaders(p: &Pending, times: bool) -> Option<tracing::field::DebugValue<&[Arc<Shader>]>> {
    times.then(|| tracing::field::debug(p.shaders.as_slice()))
}

/// Whether a wait of `waited` is said in the log ([`wait_for`]): a long one
/// once the title has its input (while it is held at its menu every draw
/// waits for the pipelines being made, and the count across the top says so).
fn long_in_play(waited: Duration, holding: bool) -> bool {
    !holding && waited >= LONG_WAIT
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock();
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock();
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]) (its heartbeat changes,
/// as when the title advances: the watchdog ends the title after 30 seconds
/// without a change), and ends the wait episodes ([`end_episode`]).
///
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("vx-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                if at != 0
                    && (WAITING.load(Ordering::Relaxed) != 0
                        || IN_WAIT.load(Ordering::Relaxed) != 0
                        || AT_PHASES.load(Ordering::Relaxed)
                        || feeds_always())
                {
                    // SAFETY: the heartbeat of this build of the title
                    // (`vx_loader::watchdog_heartbeat`), an aligned
                    // 8-byte value in its mapped data; the title only
                    // stores times there and compares them.
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    if !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else {
                            tracing::info!("title's watchdog: fed while pipelines are being made");
                        }
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock();
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        queue.requested.push_front(p.clone());
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (`PS_BakeDecorations`) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
fn claim(p: &Pending) -> bool {
    let _queue = QUEUE.lock();
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != QUEUED && state != REQUESTED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
///
/// Its creation is counted towards the in-play split
/// ([`super::blobs::in_play`]).
fn make_here(p: &Pending) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    super::blobs::in_play(|| p.make(None));
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    finished(p);
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `vx-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end.
fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    let _zone = vx_tracy::zone!("pipeline: wait past the frame's budget");
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock();
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        bump(p);
        until_made(p, left);
    }
    let whole = started.elapsed();
    BLOCKED_US.fetch_add(whole.as_micros() as u64, Ordering::Relaxed);
    let waited = whole.min(left);
    {
        let mut spent = SPENT.lock();
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.made.get().is_some();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
    say_split(p, started, whole, frame, WaitKind::Budgeted);
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed. At each wake the worker
/// making it, once one has taken it, is raised to normal priority
/// ([`boost_maker`]), outside `DONE`'s lock; `made` is looked at under the
/// lock before each wait, and set before the lock is taken to notify, so no
/// notification is missed. A pipeline still queued when the wait begins has
/// no maker to raise, and the next wake may be its own completion: the
/// worker that takes it raises itself then, the ask being made before
/// ([`boost_on_pop`]).
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    struct WaitGuard;
    impl Drop for WaitGuard {
        fn drop(&mut self) {
            DONE_WAITERS.fetch_sub(1, Ordering::SeqCst);
        }
    }
    back_off_play();
    DONE_WAITERS.fetch_add(1, Ordering::SeqCst);
    let _wg = WaitGuard;
    let (lock, done) = &DONE;
    loop {
        boost_maker(p);
        let mut held = lock.lock();
        if p.made.get().is_some() {
            break;
        }
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        let _ = done.wait_for(&mut held, rest);
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<FxHashMap<[u8; 16], Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let key = p.packed_key();
    let mut shared = SHARED.lock();
    shared.get_or_insert_with(FxHashMap::default).entry(key).or_insert_with(|| Arc::new(p)).clone()
}

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`REVIVE_SKIP_PIPELINES`).
fn queue(p: &Arc<Pending>) {
    // One made and released already has its blob: its first draw makes it,
    // unless the title created it during its world's load: a blob on disk
    // is not a live pipeline, so that one is made and kept now.
    if queue_skips_warmed(p.warmed.load(Ordering::Relaxed), p.world.load(Ordering::Relaxed)) {
        return;
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        start(p, QUEUED);
    }
}

/// Whether [`queue`] leaves a pipeline to its first draw: one warmed from
/// its blob and released, unless it is kept for the world's load.
fn queue_skips_warmed(warmed: bool, world: bool) -> bool {
    warmed && !world
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    // The world's load (after the menu's hold, before the render phases):
    // kept once made (`REVIVE_KEEP_WORLD_LOAD`, on unless `0`; ported from
    // `larpcity/larp#6458`, GPL-3.0-or-later). Otherwise these are made and
    // let go with nothing asking, and the world's first frames make them again
    // at their draws (139 in the first second of one run, a 1.6 s frame).
    if keep_world_load()
        && !p.computes()
        && in_world_load(
            PHASES_HOOKED.load(Ordering::Relaxed),
            HOLD.load(Ordering::Relaxed),
            PHASES_DONE.load(Ordering::Relaxed),
            HOLD_ENDED_MS.load(Ordering::Relaxed),
            crate::host::now_ms(),
        )
        && world_load_admits(&p)
    {
        p.world.store(true, Ordering::Relaxed);
    }
    if warm_background() == WarmBackground::Eager || !is_background_tier(&p, QUEUED) {
        queue(&p);
    } else if warm_background() == WarmBackground::InPlay {
        defer_to_play(&p);
    }
    // `REVIVE_QUAD_PREWARM`: a creation before the render phases (the menu's
    // set, the world's load) has its quad mask variant queued with it, so
    // that the hold and the load make both, and keep it (`keeps_quad_variant`,
    // under the commit guard). Without it, on a start with no list of
    // variants (a new install) each variant's first draw finds none: drawn
    // whole with its base pipeline until the workers have made it
    // (`BudgetedWait::SkipQuadVariant`, the dithered fade-in flickering), or
    // made on the draw thread with `REVIVE_QUAD_VARIANT_WAIT=1`. `shared` and
    // the queue hand back the one already queued or made, so a variant is
    // never queued twice.
    if quad_prewarm()
        && !PHASES_DONE.load(Ordering::Relaxed)
        && let Some(g) = p.graphics.as_deref()
        && g.takes_quad_mask()
    {
        let q = shared(Pending::quad_of(&p));
        if q.made.get().is_none() {
            queue(&q);
            QUAD_AT_CREATION.fetch_add(1, Ordering::Relaxed);
        }
    }
    p
}

/// Pipelines made and kept because the title created them during its
/// world's load ([`Pending::world`]).
static WORLD_LOAD_KEPT: AtomicU64 = AtomicU64::new(0);

/// The fewest creations the world's load marks to keep, and the most when
/// the Windows commit headroom is under every one of [`WORLD_LOAD_TIERS`] or
/// unknown: the world's first second made 139 at their draws in one run, so
/// this covers the entry burst while bounding what an 8-12 GB card or a
/// 16-32 GB PC holds extra.
/// Ported from `larpcity/larp#6458` (GPL-3.0-or-later).
const WORLD_LOAD_FLOOR: usize = 256;

/// The larger caps, the highest first: from this much Windows commit
/// headroom (bytes), at most this many creations.
const WORLD_LOAD_TIERS: [(u64, usize); 2] = [(16 << 30, 1024), (8 << 30, 512)];

/// The most creations the world's load marks to keep, for the Windows commit
/// headroom when the menu's hold ended: the cap of the first of
/// [`WORLD_LOAD_TIERS`] it reaches, else (or unread) [`WORLD_LOAD_FLOOR`].
fn world_load_cap(headroom_bytes: Option<u64>) -> usize {
    headroom_bytes
        .and_then(|headroom| WORLD_LOAD_TIERS.iter().find(|(from, _)| headroom >= *from))
        .map_or(WORLD_LOAD_FLOOR, |(_, cap)| *cap)
}

/// [`world_load_cap`] as read when the hold ended ([`note_hold_ended`]); the
/// floor until then, so a creation that sees the window open before it sees
/// this store is bounded by the floor.
static WORLD_LOAD_CAP: AtomicUsize = AtomicUsize::new(WORLD_LOAD_FLOOR);

/// Creations the world's load has marked ([`world_load_admits`]).
static WORLD_LOAD_MARKED: AtomicU64 = AtomicU64::new(0);

/// Whether one more creation in the world's load may be marked to keep: not
/// past [`WORLD_LOAD_CAP`], and not once Windows commit headroom is low (the
/// same 4 GiB floor that pauses drawn-pipeline retention).
fn world_load_admits(p: &Pending) -> bool {
    if p.world.load(Ordering::Relaxed) {
        return true;
    }
    let cap = WORLD_LOAD_CAP.load(Ordering::Relaxed);
    let marked = WORLD_LOAD_MARKED.load(Ordering::Relaxed);
    if world_load_reads_commit(marked, cap) {
        refresh_drawn_commit_guard();
    }
    if !world_load_may_mark(marked, cap, DRAWN_COMMIT_LOW.load(Ordering::Relaxed)) {
        return false;
    }
    take_world_load_place(&WORLD_LOAD_MARKED, cap)
}

/// Whether [`world_load_admits`] reads the commit guard first: at every
/// [`DRAWN_COMMIT_CHECK_STRIDE`]th place, and not once the cap is reached,
/// where the count stands still and every subsequent creation would read it
/// (ported from `larpcity/larp` #6845, GPL-3.0-or-later).
fn world_load_reads_commit(marked: u64, cap: usize) -> bool {
    under_world_load_cap(marked, cap) && marked.is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE)
}

/// Counts one more creation in `marked` if that leaves it within `cap`,
/// and says whether it did. Threads that ask at once for the last place
/// get it once: the count never passes the cap, so the end-of-load line's
/// `world_load_marked` is the number marked.
fn take_world_load_place(marked: &AtomicU64, cap: usize) -> bool {
    marked
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| under_world_load_cap(n, cap).then_some(n + 1))
        .is_ok()
}

/// [`world_load_admits`] for `marked` creations so far, the cap and the
/// commit guard.
fn world_load_may_mark(marked: u64, cap: usize, commit_low: bool) -> bool {
    kept_under_commit_guard(under_world_load_cap(marked, cap), commit_low)
}

/// Whether `marked` creations so far leave room for one more under `cap`.
fn under_world_load_cap(marked: u64, cap: usize) -> bool {
    usize::try_from(marked).is_ok_and(|marked| marked < cap)
}

/// Whether `REVIVE_KEEP_WORLD_LOAD` keeps the pipelines made for the world's
/// load: on by default unless an off word (`0`, `off`, `false`, `no`).
fn parse_keep_world_load(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

fn keep_world_load() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_keep_world_load(std::env::var("REVIVE_KEEP_WORLD_LOAD").ok().as_deref()))
}

/// The detour of the title's render-phase build is placed
/// ([`render_phases_hooked`]): only then does [`wait_until_all_made`] run,
/// so only then can [`PHASES_DONE`] close the world-load window.
static PHASES_HOOKED: AtomicBool = AtomicBool::new(false);

/// When (host ms) the menu's hold ended; 0 while it has not.
static HOLD_ENDED_MS: AtomicU64 = AtomicU64::new(0);

/// The longest the world-load window stays open after the hold, in case the
/// render phases are never built (a title left at its menu).
const WORLD_LOAD_WINDOW_MS: u64 = 600_000;

/// The menu's hold ended: sets the world load's cap for the commit headroom
/// now ([`world_load_cap`]) and opens the world-load window ([`in_world_load`]).
fn note_hold_ended() {
    if keep_world_load() {
        let cap = world_load_cap(SystemCommit::sample().map(|c| c.headroom()));
        WORLD_LOAD_CAP.store(cap, Ordering::Relaxed);
        HOLD_ENDED_MS.store(crate::host::now_ms().max(1), Ordering::Relaxed);
    }
    crate::host::disable_background_processing();
    super::blobs::save_after_hold();
}

/// Called when the detour of the title's render-phase build is placed.
pub(crate) fn render_phases_hooked() {
    PHASES_HOOKED.store(true, Ordering::Relaxed);
}

/// Whether a creation now falls in the world's load: the render-phase
/// detour is placed, the hold is over, the phases are not built yet, and
/// the hold ended less than [`WORLD_LOAD_WINDOW_MS`] ago. Without the
/// detour nothing would close the window, so it never opens.
fn in_world_load(hooked: bool, hold: bool, phases_done: bool, hold_ended_ms: u64, now_ms: u64) -> bool {
    hooked && !hold && !phases_done && hold_ended_ms != 0 && now_ms.saturating_sub(hold_ended_ms) < WORLD_LOAD_WINDOW_MS
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// Prewarm quad mask variants ([`Pending::quad_of`]) only for pipeline
/// keys a previous draw requested. Many pipelines share render targets
/// with fading draws but never use the mask. A first request for a new
/// variant is handled by [`ready`], including its usual cache lookup.
/// `REVIVE_QUAD_PREWARM=1` ([`quad_prewarm`]) adds the variant of every
/// pipeline that can take the mask.
/// How many threads [`pretranslate_chunk_shaders`] uses for parallel shader
/// translation: one per physical core (assuming 2-way SMT), capped at 12 so
/// overlapping shader translation with D3D12 PSO compilation never starves the
/// OS desktop or title splash.
fn pretranslate_threads_for(logical: usize) -> usize {
    if logical >= 4 {
        (logical / 2).clamp(2, 12)
    } else {
        logical.max(1)
    }
}

/// Pre-translates the unseen unique shaders of a chunk of hold-tier pipelines
/// in parallel at low background priority so workers never thundering-herd on
/// `Shader::translated` `OnceLock`s, while letting [`listed`] stream chunks to
/// D3D12 PSO workers immediately instead of blocking for the whole batch.
fn pretranslate_chunk_shaders(
    pipelines: &[Arc<Pending>],
    seen: &mut FxHashSet<usize>,
    max_threads: usize,
) -> usize {
    if pipelines.is_empty() {
        return 0;
    }
    let mut shaders: Vec<(Arc<Shader>, bool)> = Vec::new();
    for p in pipelines {
        let is_quad = p.base.is_some();
        for s in &p.shaders {
            let key = (Arc::as_ptr(s) as usize) | usize::from(is_quad && s.stage == "pixel");
            if seen.insert(key) {
                shaders.push((Arc::clone(s), is_quad && s.stage == "pixel"));
            }
        }
    }
    let count = shaders.len();
    if count == 0 {
        return 0;
    }
    let threads = max_threads.clamp(1, BOOSTABLE).min(count);
    if threads <= 1 {
        for (shader, quad) in &shaders {
            if *quad {
                let _ = shader.quad_translated();
            } else {
                let _ = shader.translated();
            }
        }
        return count;
    }
    let next_idx = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let shaders = &shaders;
            let next_idx = &next_idx;
            scope.spawn(move || {
                lower_background_thread_priority();
                loop {
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some((shader, quad)) = shaders.get(i) else { break };
                    if *quad {
                        let _ = shader.quad_translated();
                    } else {
                        let _ = shader.translated();
                    }
                }
            });
        }
    });
    count
}

fn listed() {
    HOLD.store(true, Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("vx-pipelines-listed".into()).spawn(|| {
        lower_background_thread_priority();
        let began = Instant::now();
        // Before any listed pipeline is queued: those it names are then
        // passed over undescribed (`Pending::make`).
        super::manifest::load();
        let with_variant = super::created::quads();
        let [mut queued, mut variants, mut fast_skipped, mut bg_deferred] = [0u64; 4];
        let can_fast_skip = super::manifest::mode() == super::manifest::Mode::On
            && !super::blobs::warm_from_blobs()
            && !keep_graphics_pipelines();
        let eager_bg = warm_background() == WarmBackground::Eager;
        let in_play_bg = warm_background() == WarmBackground::InPlay;
        // The shaders of the pipelines draws of earlier runs asked for
        // ([`play_rank`]).
        let mut drawn_shaders: FxHashSet<usize> = FxHashSet::default();
        let mut hold_compute: Vec<Arc<Pending>> = Vec::new();
        let mut hold_graphics: Vec<Arc<Pending>> = Vec::new();
        let mut bg_batch: Vec<Arc<Pending>> = Vec::new();
        // What the title may create next of those drawn before, and of the
        // rest ([`Pending::foreseen`]).
        let (mut foreseen, mut foreseen_undrawn): (Vec<Pending>, Vec<Pending>) = Default::default();
        // What is read here is also what the first save of the list needs
        // of the files (`super::created::seed`), so that the blobs' writer
        // does not read and key them again; only when both read whole.
        let read = super::blobs::dir().map(|dir| super::created::read_listed(dir, |pending| {
            let p = shared(pending);
            if in_play_bg && !p.computes() {
                let drawn = drawn_before(p.key());
                if drawn {
                    drawn_shaders.extend(p.shaders.iter().map(shader_id));
                }
                if let Some(next) = p.foreseen() {
                    if drawn { &mut foreseen } else { &mut foreseen_undrawn }.push(next);
                }
            }
            // Fast-path Warm::Skip directly in `listed()` for unasked non-resident
            // graphics pipelines whose blob is already on disk per the manifest,
            // bypassing QUEUE / ACTIVE_JOBS / DONE overhead for ~85k+ warm entries.
            let skip = if can_fast_skip
                && !p.computes()
                && p.base.is_none()
                && !p.world.load(Ordering::Relaxed)
                && !keep_drawn_pipeline(p.key())
                && p.asked.load(Ordering::Relaxed) == u64::MAX
                && super::manifest::expected_bytes(p.key())
                    .is_some_and(|name| super::blobs::on_disk_bytes(&name))
                && !p.shaders.is_empty()
                && super::skipped_shader(&p.shaders).is_none()
                && !is_bad_key(p.key())
                && left_out(&p.shaders).is_none()
            {
                p.skip_if_unqueued()
            } else {
                ListedSkip::Ineligible
            };
            if skip != ListedSkip::Ineligible {
                if skip == ListedSkip::First {
                    super::blobs::PASSED_OVER.fetch_add(1, Ordering::Relaxed);
                    super::manifest::SKIPPED.fetch_add(1, Ordering::Relaxed);
                }
                fast_skipped += 1;
            } else if is_background_tier(&p, QUEUED) {
                if eager_bg {
                    bg_batch.push(Arc::clone(&p));
                    queued += 1;
                } else {
                    if in_play_bg {
                        defer_to_play(&p);
                    }
                    bg_deferred += 1;
                }
            } else {
                if p.computes() {
                    hold_compute.push(Arc::clone(&p));
                } else {
                    hold_graphics.push(Arc::clone(&p));
                }
                queued += 1;
            }
            if let Some(g) = p.graphics.as_deref()
                && (with_variant.contains(p.key()) || (quad_prewarm() && g.takes_quad_mask()))
            {
                let q = shared(Pending::quad_of(&p));
                hold_graphics.push(q);
                variants += 1;
            }
            p
        }));
        // Only now: the list itself has some of them, and is handed on first.
        let mut foreseen_held = 0u64;
        for next in foreseen {
            let p = shared(next);
            if !drawn_before(p.key()) && !p.foreseen.swap(true, Ordering::Relaxed) {
                hold_graphics.push(p);
                foreseen_held += 1;
            }
        }
        queued += foreseen_held;
        // Stream hold-tier pipelines (compute first, since compute PSOs take the
        // longest to compile) in chunks so D3D12 PSO workers start compiling after
        // ~1-2 s while shader translation overlaps on remaining chunks.
        const PRETRANSLATE_CHUNK: usize = 256;
        let hold_tier = hold_compute.len() + hold_graphics.len();
        if super::waited::on() {
            order_by_waits(&mut hold_graphics);
        }
        hold_compute.extend(hold_graphics);
        let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
        let pretranslate_threads = pretranslate_threads_for(logical);
        let pretranslate_began = Instant::now();
        let mut seen_shaders: FxHashSet<usize> = FxHashSet::default();
        let mut pretranslated = 0usize;
        // All of it at once: the time left is not one of the chunks so far.
        hold_compute.iter().for_each(work::plan);
        for chunk in hold_compute.chunks(PRETRANSLATE_CHUNK) {
            pretranslated += pretranslate_chunk_shaders(chunk, &mut seen_shaders, pretranslate_threads);
            for p in chunk {
                queue(p);
                work::unplan(p);
            }
        }
        if pretranslated > 0 {
            tracing::info!(
                unique_shaders = pretranslated,
                held_total = hold_tier,
                threads = pretranslate_threads,
                chunk_size = PRETRANSLATE_CHUNK,
                ms = pretranslate_began.elapsed().as_millis() as u64,
                "pipelines: pre-translated unique shaders for held pipelines"
            );
        }
        for p in &bg_batch {
            queue(p);
        }
        let without_shader = match read {
            Some(Ok(read)) => {
                let n = read.without_shader;
                super::created::seed(read);
                n
            }
            Some(Err(e)) => {
                tracing::warn!(error = %e, "pipelines: the listed creations could not be read");
                0
            }
            None => 0,
        };
        let total_listed = queued + fast_skipped + bg_deferred + without_shader;
        LISTED_COUNT.store(total_listed, Ordering::Relaxed);
        tracing::info!(
            listed = total_listed,
            queued,
            fast_skipped,
            hold_tier,
            background_tier = bg_batch.len(),
            background_deferred = bg_deferred,
            quad_mask_variants = variants,
            foreseen = foreseen_held,
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            "pipelines: those of the title's creations in earlier runs are queued"
        );
        LISTED_QUEUED.store(true, Ordering::Relaxed);
        if in_play_bg {
            // This thread has nothing left to queue: it goes on as the lane's.
            let last: Vec<_> = foreseen_undrawn.into_iter().map(shared).filter(|p| !p.play_listed.swap(true, Ordering::Relaxed)).collect();
            play_lane(&drawn_shaders, last);
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    }
    progress();
}

/// `REVIVE_QUAD_PREWARM=1`: [`listed`] and [`created`] also prewarm the quad
/// mask variant of every pipeline that can take the mask
/// (`GraphicsState::takes_quad_mask`), not only those a draw asked for in an
/// earlier run. Opt-in: upstream's #109 narrowed the startup prewarm to
/// previously used variants because guessing caused real creations on warm
/// starts. Since v1.2.1 every quad mask variant made is kept resident while
/// the commit headroom holds (`keeps_quad_variant`), so the guessed ones cost
/// memory too; the drawn-pipeline commit guard pauses that.
fn quad_prewarm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_quad_prewarm(std::env::var("REVIVE_QUAD_PREWARM").ok().as_deref());
        if on {
            tracing::info!("pipelines (REVIVE_QUAD_PREWARM): quad mask variants of every depth-tested triangle pipeline are prewarmed");
        }
        on
    })
}

/// The value of `REVIVE_QUAD_PREWARM`: on only for `1`.
fn parse_quad_prewarm(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Quad mask variants queued with their pipeline's creation before the
/// render phases (`REVIVE_QUAD_PREWARM`).
static QUAD_AT_CREATION: AtomicU64 = AtomicU64::new(0);

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// Whether the title is kept at its menu ([`holding_input`]).
static HOLD: AtomicBool = AtomicBool::new(false);

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// with the listed pipelines queued. The title's menu shows and its world
/// does not start; the menu's own first batch is created within 4 s of
/// the first creation (58,003 graphics pipelines), far
/// faster than the workers make it, so a queue that long empty has no
/// more coming before a button is pressed. Held once: the pipelines the title creates
/// later (the second batch of a first run, with no list; tens in play)
/// are made beside the title.
pub fn holding_input() -> bool {
    HOLD.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);
const HOLD_EMPTY_WARM: Duration = Duration::from_millis(500);

/// The title's render phases are built ([`wait_until_all_made`] returned):
/// its creations from then are in play.
static PHASES_DONE: AtomicBool = AtomicBool::new(false);

/// Whether the title's world is built, or that cannot be told (its
/// render-phase build is not hooked, [`PHASES_HOOKED`]).
pub(crate) fn world_built() -> bool {
    PHASES_DONE.load(Ordering::Relaxed) || !PHASES_HOOKED.load(Ordering::Relaxed)
}

/// Whether the title is held at its menu or loads its world, not in play: a
/// first start makes the world's pipelines only then ([`listed`]).
fn before_play() -> bool {
    HOLD.load(Ordering::Relaxed) || !world_built()
}

/// With pipelines waiting and none made for this long, the title is held for
/// them no more ([`progress`], [`wait_until_all_made`]): prevents an infinite
/// hang at the menu if a worker stalls.
/// Ported from `iceboerg00/larp-amd` (`3b762b79`, GPL-3.0-or-later).
const HOLD_STUCK: Duration = Duration::from_secs(180);

/// None was made for [`HOLD_STUCK`] with some waiting, and none has been since.
static STUCK: AtomicBool = AtomicBool::new(false);

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

pub fn wait_until_all_made() {
    let began = Instant::now();
    let waiting = HOLD_WAITING.load(Ordering::Relaxed);
    feeder();
    AT_PHASES.store(true, Ordering::Relaxed);
    while HOLD_WAITING.load(Ordering::Relaxed) > 0 && !STUCK.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    let still_waiting = HOLD_WAITING.load(Ordering::Relaxed);
    if still_waiting > 0 {
        tracing::warn!(
            still_waiting,
            ms = began.elapsed().as_millis() as u64,
            "pipelines: the title's render phases are built with pipelines still waiting that are not being made; \
             the title goes on without them"
        );
    }
    PHASES_DONE.store(true, Ordering::Relaxed);
    tracing::info!(
        queued_at_its_start = waiting,
        background_remaining = WAITING.load(Ordering::Relaxed),
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every hold-tier pipeline was made"
    );
    if keep_world_load() {
        tracing::info!(
            world_load_kept = WORLD_LOAD_KEPT.load(Ordering::Relaxed),
            world_load_marked = WORLD_LOAD_MARKED.load(Ordering::Relaxed),
            world_load_cap = WORLD_LOAD_CAP.load(Ordering::Relaxed),
            "pipelines: the world's load is over, no more of its pipelines are marked to keep (REVIVE_KEEP_WORLD_LOAD=0 to disable)"
        );
    }
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// One left the queue made.
fn finished(p: &Pending) {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    work::done(p);
    if p.counts_for_hold.swap(false, Ordering::AcqRel) {
        HOLD_WAITING.fetch_sub(1, Ordering::Relaxed);
    }
    if WAITING.fetch_sub(1, Ordering::AcqRel) == 1 {
        notify_done();
        say_drained();
    }
}

/// Whether a draw's translation may wait for a pipeline compile now: one
/// outside the background lane is queued and not made (asked for by a draw,
/// or bound ahead of one, or of the hold tier: [`HOLD_WAITING`]), or a title
/// thread waits for one ([`IN_WAIT`]) or makes one ([`HERE_NOW`]). The
/// prefix send (`REVIVE_THIN_PREFIX_SEND`) goes only while not, so that a
/// rewrite does not wait at its gate behind a compile. Conservative (any
/// pipeline, not only the submission's), one look at three counters.
pub(crate) fn asked_unmade() -> bool {
    HOLD_WAITING.load(Ordering::Relaxed) != 0
        || IN_WAIT.load(Ordering::Relaxed) != 0
        || HERE_NOW.load(Ordering::Relaxed) != 0
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made, a bar and "made / of" for
/// the batch since the queue was last empty (while the title is held, and
/// later for a batch of [`SHOWN_FROM`] or more), and that ends the hold.
fn progress() {
    /// A batch smaller than this after the hold is not shown: a handful
    /// made in play would flash the bar.
    const SHOWN_FROM: u64 = 10;
    let spawned = std::thread::Builder::new().name("vx-pipelines-progress".into()).spawn(|| {
        // What was finished when the batch began, and since when the queue is empty.
        let mut batch_from = FINISHED.load(Ordering::Relaxed);
        let mut task = Task::new();
        let mut empty_since: Option<Instant> = None;
        let mut shown: Option<(u64, u64, bool, Option<Shown>)> = None;
        let mut time_left = TimeLeft::new();
        let mut said = Shown::Estimating;
        let mut last_commit_sample = Instant::now();
        let mut commit_warning_active = false;
        let mut still = (FINISHED.load(Ordering::Relaxed), Instant::now());
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let finished_now = FINISHED.load(Ordering::Relaxed);
            let all_waiting = WAITING.load(Ordering::Relaxed);
            if finished_now != still.0 || all_waiting == 0 {
                still = (finished_now, Instant::now());
                STUCK.store(false, Ordering::Relaxed);
            } else if !STUCK.load(Ordering::Relaxed) && still.1.elapsed() >= HOLD_STUCK {
                let lanes = {
                    let q = QUEUE.lock();
                    [q.requested.len(), q.compute_queued.len(), q.queued.len(), q.background_queued.len()]
                };
                tracing::warn!(
                    waiting = all_waiting,
                    hold_waiting = HOLD_WAITING.load(Ordering::Relaxed),
                    s = HOLD_STUCK.as_secs(),
                    workers_busy = BUSY.load(Ordering::Relaxed),
                    title_threads_making = HERE_NOW.load(Ordering::Relaxed),
                    queued_requested_compute_graphics_bg = ?lanes,
                    held = HOLD.load(Ordering::Relaxed),
                    "pipelines: none was made for this long with these still waiting; the title is held for them no \
                     more (a draw with one of them is left out until it is made)"
                );
                STUCK.store(true, Ordering::Relaxed);
                if HOLD.swap(false, Ordering::Relaxed) {
                    note_hold_ended();
                }
                if shown.take().is_some() {
                    crate::overlay::hide_top();
                }
            }
            if STUCK.load(Ordering::Relaxed) {
                continue;
            }
            if last_commit_sample.elapsed() >= COMMIT_SAMPLE_INTERVAL {
                last_commit_sample = Instant::now();
                if let Some(commit) = SystemCommit::sample() {
                    if keep_graphics_pipelines() {
                        let low = commit.headroom() < LOW_COMMIT_HEADROOM_BYTES;
                        if low && !commit_warning_active {
                            commit.report(LOW_COMMIT_HEADROOM_BYTES, "running");
                        }
                        commit_warning_active = low;
                    }
                    apply_drawn_commit_guard(&commit);
                }
            }
            let hold = HOLD.load(Ordering::Relaxed);
            let waiting = if hold {
                HOLD_WAITING.load(Ordering::Relaxed)
            } else {
                WAITING.load(Ordering::Relaxed)
            };
            let made = FINISHED.load(Ordering::Relaxed).saturating_sub(batch_from);
            let of = made + waiting;
            // One passed over at the menu has its entry on disk: a cached one too.
            let cached =
                super::blobs::LOADED.load(Ordering::Relaxed) + super::blobs::PASSED_OVER.load(Ordering::Relaxed);
            let compiled = super::blobs::MADE.load(Ordering::Relaxed);
            let loading_cache = task.loading(Instant::now(), Done { cached, compiled });
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                let settle = if LISTED_COUNT.load(Ordering::Relaxed) > 0 {
                    HOLD_EMPTY_WARM
                } else {
                    HOLD_EMPTY
                };
                if hold && LISTED_QUEUED.load(Ordering::Relaxed) && since.elapsed() >= settle {
                    note_hold_ended();
                    HOLD.store(false, Ordering::Relaxed);
                    let (shader_cache_hits, shader_cache_misses) = crate::shader_cache::counts();
                    let (link_hits, link_misses, link_shared) = super::host::link_counts();
                    // The `_s` times are thread-seconds summed over every
                    // thread since the start, as in the "host pipelines: all
                    // made" line: they run past the wall time with workers
                    // side by side.
                    let secs = |ns: &AtomicU64| ns.load(Ordering::Relaxed) as f64 / 1e9;
                    tracing::info!(
                        made,
                        resident_graphics = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
                        loaded_with_blob = super::blobs::LOADED.load(Ordering::Relaxed),
                        skipped_with_blob = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
                        created_without_blob = super::blobs::MADE.load(Ordering::Relaxed),
                        manifest_skipped = super::manifest::SKIPPED.load(Ordering::Relaxed),
                        translating_s = format_args!("{:.1}", secs(&super::TRANSLATION_NS[0])),
                        waiting_for_translations_s = format_args!("{:.1}", secs(&super::TRANSLATION_NS[1])),
                        workers_making_s = format_args!("{:.1}", secs(&WORKER_NS[1])),
                        pipeline_queue_peak = HOLD_PEAK.load(Ordering::Relaxed),
                        blob_writer_queue_peak = super::blobs::queue_peak(),
                        link_hits, link_misses, link_shared,
                        shader_cache_hits,
                        shader_cache_misses,
                        worker_priority_boosts = BOOSTS.load(Ordering::Relaxed),
                        "pipelines: every queued one is made, the title gets its input"
                    );
                    if quad_prewarm() {
                        tracing::info!(
                            quad_variants_at_creation = QUAD_AT_CREATION.load(Ordering::Relaxed),
                            "pipelines (REVIVE_QUAD_PREWARM): quad mask variants queued with their pipeline's creation"
                        );
                    }
                    if preload_asked(std::env::var("REVIVE_PRELOAD").ok().as_deref()) {
                        preload_done(made);
                    }
                }
                if !HOLD.load(Ordering::Relaxed) {
                    batch_from = FINISHED.load(Ordering::Relaxed);
                    // The next batch has a task and a pace of its own.
                    task = Task::new();
                    (time_left, said) = (TimeLeft::new(), Shown::Estimating);
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            // Not told in play, once the title's world is built.
            let (work_done, work_left) = work::counts();
            let left = before_play().then(|| time_left.update(Instant::now(), work_done, work_left));
            if let Some(now) = left.filter(|&now| now != said) {
                said = now;
                tracing::info!(made, of, work_done, work_left, time_left = ?now, "pipelines: the time left shown");
            }
            if (hold || of >= SHOWN_FROM) && shown != Some((made, of, loading_cache, left)) {
                shown = Some((made, of, loading_cache, left));
                let panel = progress_panel(made, of, loading_cache, left);
                // In ReVIve's look where the skin paints it (this thread is not the present's).
                match crate::overlay::corner_skin().and_then(|skin| skin(&panel, crate::overlay::corner_scale_now())) {
                    Some(picture) => crate::overlay::show_picture_at_top(std::sync::Arc::new(picture)),
                    None => crate::overlay::show_at_top(panel),
                }
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        note_hold_ended();
        HOLD.store(false, Ordering::Relaxed);
    }
}

/// The progress panel: the count, a bar under it and, before play,
/// the time left in the middle under the bar, the panel widened for a
/// title longer than the English one ([`crate::overlay::Panel::fit`]).
fn progress_panel(made: u64, of: u64, loading_cache: bool, left: Option<Shown>) -> crate::overlay::Panel {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    const COLUMNS: u16 = 40;
    let key = if loading_cache { "overlay.loading_pipelines" } else { "overlay.compiling_pipelines" };
    let title = vx_core::i18n::text(key);
    let count = format!("{made} / {of}");
    let count_w = vx_core::i18n::display_width(&count) as u16;
    let filled = if of == 0 { u16::MAX } else { (made * u64::from(u16::MAX) / of) as u16 };
    // ReVIve: its wordmark over the bar, the bar in the theme's accent.
    let percent = if of == 0 { 100 } else { made * 100 / of };
    let title_upper = title.to_uppercase();
    let title_w = vx_core::i18n::display_width(&title_upper) as u16;
    let mut panel = Panel {
        columns: COLUMNS,
        rows: vec![
            Row {
                band: Band::Title,
                spans: crate::overlay::brand::spans(0)
                    .into_iter()
                    .chain([Span { column: COLUMNS.saturating_sub(title_w), text: title_upper, tone: Tone::Dim }])
                    .collect(),
            },
            Row {
                band: Band::Plain,
                spans: vec![
                    Span { column: 0, text: format!("{percent}%"), tone: Tone::Heading },
                    Span { column: COLUMNS.saturating_sub(count_w), text: count, tone: Tone::Value },
                ],
            },
            Row { band: Band::Meter { parts: vec![(filled, crate::overlay::brand::skin().accent)], mark: None, thick: 4 }, spans: Vec::new() },
        ],
    };
    if let Some(left) = left {
        panel.rows.push(Row { band: Band::Centred, spans: vec![Span { column: 0, text: left.text(), tone: Tone::Dim }] });
    }
    panel.fit(COLUMNS)
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame).
fn run_with_frame_budget(
    p: &Pending,
    spent_lock: &Mutex<(u64, Duration)>,
    budget: Duration,
    frame: u64,
    f: impl FnOnce(Duration),
) {
    let left = {
        let mut spent = spent_lock.lock();
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    f(left);
    let whole = started.elapsed();
    BLOCKED_US.fetch_add(whole.as_micros() as u64, Ordering::Relaxed);
    let waited = whole.min(left);
    {
        let mut spent = spent_lock.lock();
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::PipelineWaitUs, whole.as_micros() as u64);
    say_split(p, started, whole, frame, WaitKind::Budgeted);
}

fn wait(p: &Pending, frame: u64) {
    let _zone = vx_tracy::zone!("pipeline: wait in the frame's budget");
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(p, &SPENT, WAIT_BUDGET, frame, |left| {
        // (A graphics pipeline takes a driver well under the budget mostly;
        // one made here can take longer, and the frame's budget is spent then.)
        if !p.computes() && claim(p) {
            make_here(p);
        } else {
            until_made(p, left);
        }
    });
}

/// Waits up to `budget` per title frame (shared across all threads) for a
/// worker to finish `p`, never calling `make_here()` on the title thread.
fn wait_budgeted(p: &Pending, frame: u64, budget: Duration) {
    let _zone = vx_tracy::zone!("pipeline: budgeted worker wait");
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(p, &SPENT, budget, frame, |left| {
        until_made(p, left);
    });
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 1;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

struct Queue {
    /// Compute pipelines, made ahead of the graphics variants: the slowest
    /// to make start with every worker free, not as the last few.
    compute_queued: VecDeque<Arc<Pending>>,
    queued: VecDeque<Arc<Pending>>,
    /// Low-priority background warming lane for never-drawn graphics pipelines:
    /// popped only after `requested`, `compute_queued`, and `queued` are empty.
    background_queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
    /// The lane made in play ([`play_lane`]): never-drawn graphics pipelines,
    /// which stand as not queued ([`NOT_QUEUED`]) until a worker takes one,
    /// so that neither [`WAITING`] nor [`HOLD_WAITING`] counts them.
    play: VecDeque<Arc<Pending>>,
    /// How many of that lane may be in the making at once (0: it is closed or
    /// paused), and how many are.
    play_cap: usize,
    play_making: usize,
    /// The shaders ([`stage_keys`]) whose first pipeline a worker is making
    /// now, with that worker, until it comes for its next one
    /// ([`Queue::done`]); kept only with `REVIVE_COMPILE_DEDUP`.
    compiling: Vec<(usize, usize)>,
    /// Every shader a worker has begun a pipeline of ([`Queue::begin`]).
    compile_started: Option<FxHashSet<usize>>,
    /// How far into the queued lanes [`Queue::pop`] looks for a pipeline
    /// none of whose shaders is in [`Queue::compiling`] ([`compile_lookahead`],
    /// 0: it takes the first); `None` until first read.
    lookahead: Option<usize>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            compute_queued: VecDeque::new(),
            queued: VecDeque::new(),
            background_queued: VecDeque::new(),
            requested: VecDeque::new(),
            play: VecDeque::new(),
            play_cap: 0,
            play_making: 0,
            compiling: Vec::new(),
            compile_started: None,
            lookahead: None,
        }
    }

    /// Worker `worker` made what it took last: its shaders are free for the
    /// others ([`Queue::compiling`]).
    fn done(&mut self, worker: usize) {
        self.compiling.retain(|&(w, _)| w != worker);
    }

    /// Worker `worker` begins `p`: those of its shaders no worker began a
    /// pipeline of before are being compiled by it ([`Queue::compiling`]).
    fn begin(&mut self, worker: usize, p: &Pending) {
        let started = self.compile_started.get_or_insert_with(FxHashSet::default);
        for key in stage_keys(p) {
            if started.insert(key) {
                self.compiling.push((worker, key));
            }
        }
    }

    /// Queues a pipeline, or puts a queued one among those asked for.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    #[cfg(test)]
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_in_lane(p, priority, false)
    }

    fn push_in_lane(&mut self, p: &Arc<Pending>, priority: u8, background: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        // queue() may have seen an unwarmed job just before listed() won
        // the lock. A draw request or a world-load keep still needs a PSO.
        if prev >= priority
            || (priority == QUEUED && queue_skips_warmed(p.warmed.load(Ordering::Relaxed), p.world.load(Ordering::Relaxed)))
        {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if p.computes() {
            self.compute_queued.push_back(p.clone());
        } else if background {
            self.background_queued.push_back(p.clone());
        } else {
            self.queued.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    /// The next pipeline for worker `worker` to make, marked as being made
    /// by it ([`Pending::maker`]) under the queue's lock.
    fn pop(&mut self, worker: usize) -> Option<Arc<Pending>> {
        self.done(worker);
        let lookahead = *self.lookahead.get_or_insert_with(compile_lookahead);
        // A requested entry can have been claimed by a title thread ([`claim`]).
        let requested = std::iter::from_fn(|| self.requested.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED);
        // A queued entry can have been asked for since, and claimed. Only the
        // graphics lanes look ahead: one asked for goes first whatever it
        // shares, and a compute pipeline is the slowest to wait for.
        let p = requested
            .or_else(|| {
                std::iter::from_fn(|| self.compute_queued.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
            })
            .or_else(|| pop_queued(&mut self.queued, &self.compiling, lookahead))
            .or_else(|| pop_queued(&mut self.background_queued, &self.compiling, lookahead))?;
        if lookahead != 0 {
            self.begin(worker, &p);
        }
        p.queue_state.store(MAKING, Ordering::Relaxed);
        p.maker.store(worker_id(worker), Ordering::Release);
        Some(p)
    }

    /// The next pipeline of the lane made in play for worker `worker`, marked
    /// as [`Queue::pop`] marks one, once that has none: no more than
    /// [`Queue::play_cap`] at once, and none while another is `wanted`
    /// ([`others_wanted`]). One asked for, queued, made or passed over since
    /// it was handed to the lane is left out.
    fn pop_play(&mut self, worker: usize, wanted: bool) -> Option<Arc<Pending>> {
        if wanted || self.play_making >= self.play_cap {
            return None;
        }
        let p = std::iter::from_fn(|| self.play.pop_front()).find(|p| left_for_play(p))?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        p.maker.store(worker_id(worker), Ordering::Release);
        p.play_taken.store(true, Ordering::Relaxed);
        self.play_making += 1;
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// What the workers tell `p`'s shaders apart by ([`Queue::compiling`]): each
/// shared container, never freed (`super::shader`), and the low bit for a
/// quad mask variant's pixel stage, which is a program of its own.
fn stage_keys(p: &Pending) -> impl Iterator<Item = usize> + '_ {
    let quad = p.base.is_some();
    p.shaders
        .iter()
        .map(move |s| shader_id(s) | usize::from(quad && s.stage == "pixel"))
}

/// The next queued pipeline of `lane`: the first one none of whose shaders
/// another worker is compiling ([`Queue::compiling`]) among the first
/// `lookahead`, else the first. With `lookahead` 0 the first, as before
/// `REVIVE_COMPILE_DEDUP`.
///
/// A material's variants stand side by side in the queue and share their
/// shaders. Two workers that take two of them at once both stand for the
/// same translation (one makes it, the other waits on it,
/// `super::Shader::translated`) and give the driver the same new programs
/// at the same time; taking a pipeline of other shaders meanwhile keeps
/// them both working. Only the order the queued are taken in changes.
///
/// Ported from skuza-oss/vodka e29d946 (GPL-3.0-or-later), its compile
/// deduplication (larpcity/larp#4434, a cold-cache processor saving measured
/// by its own users on other cards; not measured here).
fn pop_queued(lane: &mut VecDeque<Arc<Pending>>, compiling: &[(usize, usize)], lookahead: usize) -> Option<Arc<Pending>> {
    let queued = |p: &Arc<Pending>| p.queue_state.load(Ordering::Relaxed) == QUEUED;
    while lane.front().is_some_and(|p| !queued(p)) {
        lane.pop_front();
    }
    if lookahead == 0 || compiling.is_empty() {
        return lane.pop_front();
    }
    let free = |p: &Arc<Pending>| !stage_keys(p).any(|key| compiling.iter().any(|&(_, c)| c == key));
    let at = lane.iter().take(lookahead).position(|p| queued(p) && free(p)).unwrap_or(0);
    lane.remove(at)
}

/// How far [`pop_queued`] looks: `REVIVE_COMPILE_LOOKAHEAD` (default 256,
/// 1 to 4096) with `REVIVE_COMPILE_DEDUP` on, else 0.
fn compile_lookahead() -> usize {
    static LOOKAHEAD: OnceLock<usize> = OnceLock::new();
    *LOOKAHEAD.get_or_init(|| {
        let lookahead = parse_compile_lookahead(
            std::env::var("REVIVE_COMPILE_DEDUP").ok().as_deref(),
            std::env::var("REVIVE_COMPILE_LOOKAHEAD").ok().as_deref(),
        );
        if lookahead != 0 {
            tracing::info!(
                lookahead,
                "pipelines: a worker takes a queued pipeline whose new shaders no other worker is compiling (REVIVE_COMPILE_DEDUP)"
            );
        }
        lookahead
    })
}

fn parse_compile_lookahead(dedup: Option<&str>, lookahead: Option<&str>) -> usize {
    const DEFAULT: usize = 256;
    let on = dedup.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
    if !on {
        return 0;
    }
    lookahead.and_then(|v| v.trim().parse::<usize>().ok()).filter(|&n| n > 0).map_or(DEFAULT, |n| n.min(4096))
}

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    // An ask looks under the lock ([`Queue::push`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    if priority != REQUESTED && p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if priority == REQUESTED {
        back_off_play();
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make(None);
        }
        return;
    }
    let background = is_background_tier(p, priority);
    if !background {
        work::plan(p);
    }
    let mut queue = QUEUE.lock();
    if let Some(new) = queue.push_in_lane(p, priority, background) {
        if new {
            if !background && !p.counts_for_hold.swap(true, Ordering::AcqRel) {
                HOLD_WAITING.fetch_add(1, Ordering::Relaxed);
            }
            let waiting = WAITING.fetch_add(1, Ordering::Relaxed) + 1;
            PEAK.fetch_max(waiting, Ordering::Relaxed);
            HOLD_PEAK.fetch_max(waiting, Ordering::Relaxed);
        } else if !background && !p.counts_for_hold.swap(true, Ordering::AcqRel) {
            // Promoted from background lane to hold/requested lane while queued.
            HOLD_WAITING.fetch_add(1, Ordering::Relaxed);
        }
        AVAILABLE.notify_one();
    }
}

/// The next pipeline for worker `worker`, and whether it is one of the lane
/// made in play ([`play_lane`]).
fn next(worker: usize) -> (Arc<Pending>, bool) {
    let mut queue = QUEUE.lock();
    loop {
        if let Some(p) = queue.pop(worker) {
            return (p, false);
        }
        if let Some(p) = queue.pop_play(worker, others_wanted() || play_paused()) {
            return (p, true);
        }
        AVAILABLE.wait(&mut queue);
    }
}

/// Whether a pipeline that is not of the lane made in play is queued or being
/// made, or a thread waits for any: the lane hands out none meanwhile.
fn others_wanted() -> bool {
    WAITING.load(Ordering::Relaxed) != 0 || DONE_WAITERS.load(Ordering::Relaxed) != 0
}

/// How long the lane made in play stands back after a sign that the title
/// needs the processors (`REVIVE_WARM_BACKOFF_MS`, only with
/// `REVIVE_WARM_BACKGROUND=auto`): `None` while it does not.
///
/// [`others_wanted`] holds the lane back only while urgent work is queued
/// or waited for at that instant. In an area change the title asks for its
/// pipelines one after another, and a background compile of 0.2 to 0.7 s
/// that starts in the gap between two of them still runs when the next one
/// comes; a slow frame says the same of the title's own threads. After
/// either the lane takes nothing new for a while ([`back_off_play`]).
/// Pipelines it is making then are finished.
///
/// Ported from PengVIn bd66bed (GPL-3.0-or-later), its warm-up pacing
/// (`back_off`, 750 ms, and its slow-frame test); its pressure readings are
/// Linux's and are not taken.
fn warm_backoff() -> Option<Duration> {
    static BACKOFF: OnceLock<Option<Duration>> = OnceLock::new();
    *BACKOFF.get_or_init(|| {
        let raw = std::env::var("REVIVE_WARM_BACKOFF_MS").ok();
        let backoff = parse_warm_backoff(raw.as_deref()).filter(|_| warm_background() == WarmBackground::InPlay);
        if let Some(d) = backoff {
            tracing::info!(
                ms = d.as_millis() as u64,
                "pipelines in play: the lane stands back after an urgent pipeline or a slow frame (REVIVE_WARM_BACKOFF_MS)"
            );
        }
        backoff
    })
}

/// The back-off PengVIn uses ([`warm_backoff`]).
const WARM_BACKOFF_DEFAULT: Duration = Duration::from_millis(750);

/// The words `REVIVE_WARM_BACKOFF_MS` takes: unset, `0` or `off` for none
/// (the lane as it was), `on` for [`WARM_BACKOFF_DEFAULT`], or milliseconds
/// (up to a minute).
fn parse_warm_backoff(raw: Option<&str>) -> Option<Duration> {
    let raw = raw?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "" | "0" | "off" | "false" | "no" => None,
        "on" | "true" | "yes" => Some(WARM_BACKOFF_DEFAULT),
        ms => ms.parse::<u64>().ok().filter(|&ms| ms > 0).map(|ms| Duration::from_millis(ms.min(60_000))),
    }
}

/// Microseconds since the first look at this clock: the lane's pause and the
/// presents' pace are kept in these.
fn pace_now_us() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    u64::try_from(EPOCH.get_or_init(Instant::now).elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// Until when (in [`pace_now_us`]) the lane made in play takes nothing new;
/// 0: never paused.
static PLAY_PAUSE_UNTIL: AtomicU64 = AtomicU64::new(0);

/// A pipeline is urgent, or a frame was slow: the lane takes nothing new for
/// [`warm_backoff`] from now (later, if it was paused longer already).
fn back_off_play() {
    if let Some(d) = warm_backoff() {
        let until = pace_now_us().saturating_add(u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
        PLAY_PAUSE_UNTIL.fetch_max(until, Ordering::Relaxed);
    }
}

/// Whether the lane made in play stands back now ([`back_off_play`]).
fn play_paused() -> bool {
    paused_at(PLAY_PAUSE_UNTIL.load(Ordering::Relaxed), pace_now_us())
}

fn paused_at(until_us: u64, now_us: u64) -> bool {
    until_us > now_us
}

/// The pace of the title's presents: a frame much slower than the usual is a
/// sign that its threads want the processors ([`note_present`]).
#[derive(Clone, Copy, Debug, Default)]
struct Pace {
    /// The last present (0: none yet) and the usual time between two, in µs
    /// (0: not known yet).
    last_us: u64,
    usual_us: u64,
}

impl Pace {
    /// Frames this short or long say nothing of the usual pace: a burst of
    /// presents, or a load or a pause.
    const USUAL_FROM_US: u64 = 1_000;
    const USUAL_TO_US: u64 = 150_000;

    /// A present at `now_us`: whether the frame it ends was slow, over one and
    /// a half times the usual plus 2 ms. The usual follows frames of 1 to 150 ms
    /// at 1/32 a frame.
    fn present(&mut self, now_us: u64) -> bool {
        let last = std::mem::replace(&mut self.last_us, now_us);
        if last == 0 {
            return false;
        }
        let frame = now_us.saturating_sub(last);
        let slow = self.usual_us != 0 && frame > self.usual_us.saturating_mul(3) / 2 + 2_000;
        if (Self::USUAL_FROM_US..=Self::USUAL_TO_US).contains(&frame) {
            self.usual_us = if self.usual_us == 0 { frame } else { (self.usual_us * 31 + frame) / 32 };
        }
        slow
    }
}

/// The title presented a frame (`crate::host`): one that was slow makes the
/// lane made in play stand back ([`back_off_play`]). Nothing without
/// [`warm_backoff`].
pub(crate) fn note_present() {
    if warm_backoff().is_none() {
        return;
    }
    static PACE: Mutex<Pace> = Mutex::new(Pace { last_us: 0, usual_us: 0 });
    if PACE.lock().present(pace_now_us()) {
        back_off_play();
    }
}

/// A worker is done with `p` (or lost with it, [`lost`]): counted as finished
/// unless it was taken from the lane made in play, which neither the progress
/// nor the hold counts. One released by its worker can be asked for and taken
/// by another before the first gets here: each counts off one of the two,
/// whichever comes first.
fn left_worker(p: &Pending) {
    if p.play_taken.swap(false, Ordering::AcqRel) {
        let mut queue = QUEUE.lock();
        queue.play_making = queue.play_making.saturating_sub(1);
    } else {
        finished(p);
    }
}

/// Pipelines handed to the lane made in play that it has not taken in yet
/// ([`take_handed`]).
static PLAY_HANDED: Mutex<Vec<Arc<Pending>>> = Mutex::new(Vec::new());

/// Graphics pipelines drawn for the first time in this run, for the lane to
/// make what the title may create next of them ([`Pending::foreseen`]).
static DRAWN_NOW: Mutex<Vec<Arc<Pending>>> = Mutex::new(Vec::new());

/// The lane made in play has ended for this run ([`end_lane`]).
static PLAY_ENDED: AtomicBool = AtomicBool::new(false);

/// Leaves `p`, created by the title or listed and drawn by no earlier run, to
/// the lane made in play. On the title's thread: no more than a push.
fn defer_to_play(p: &Arc<Pending>) {
    if p.warmed.load(Ordering::Relaxed)
        || PLAY_ENDED.load(Ordering::Relaxed)
        || p.play_listed.swap(true, Ordering::Relaxed)
    {
        return;
    }
    PLAY_HANDED.lock().push(p.clone());
}

/// Whether nothing has made `p`, makes it or asks for it yet, and it was not
/// passed over for its blob on disk.
fn left_for_play(p: &Pending) -> bool {
    p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED
        && p.asked.load(Ordering::Relaxed) == u64::MAX
        && !p.warmed.load(Ordering::Relaxed)
        && p.made.get().is_none()
}

/// A shader as [`play_rank`] tells it apart: every container has one
/// (`super::shader`).
fn shader_id(s: &Arc<Shader>) -> usize {
    Arc::as_ptr(s) as usize
}

/// The place of a pipeline in the lane made in play: first those that share a
/// shader with one drawn before (`shared` of its `of` shaders), then those
/// that draw to colour targets without a depth test (`effect`), then the
/// rest. One vertex program can be shared by a great many, so among the first
/// those with every shader of theirs drawn go ahead, then the effects.
fn play_rank(shared: usize, of: usize, effect: bool) -> u8 {
    match (shared, effect) {
        (0, true) => 3,
        (0, false) => 4,
        (n, _) if n == of => 0,
        (_, true) => 1,
        (_, false) => 2,
    }
}

/// Puts `jobs` in the order the lane made in play takes them ([`play_rank`]),
/// those with the same last shader (a pixel program, mostly) side by side so
/// that a worker keeps its translation from one to the next ([`Passing`]).
/// Each key is made once, on the lane's own thread.
fn play_order(jobs: &mut [Arc<Pending>], drawn_shaders: &FxHashSet<usize>) {
    let by_waits = super::waited::on();
    jobs.sort_by_cached_key(|p| {
        let shared = p.shaders.iter().filter(|s| drawn_shaders.contains(&shader_id(s))).count();
        let effect = p.graphics.as_deref().is_some_and(GraphicsState::draws_without_depth);
        // Ahead of the rank, with `REVIVE_WARM_BY_WAITS`: what first draws
        // of earlier runs waited for longest and most often ([`order_by_waits`]).
        let waited = if by_waits { super::waited::priority_of(&p.key) } else { 0 };
        (
            std::cmp::Reverse(waited),
            play_rank(shared, p.shaders.len(), effect),
            p.shaders.last().map(shader_id),
        )
    });
}

/// Puts `jobs` in the order of what first draws of earlier runs waited for
/// longest and most often (`super::waited`, `REVIVE_WARM_BY_WAITS`), the
/// list's own order among equals. The menu's hold makes all of them before
/// the world in any order; this one counts where it ends with some still
/// unmade ([`HOLD_STUCK`]).
fn order_by_waits(jobs: &mut [Arc<Pending>]) {
    jobs.sort_by_cached_key(|p| std::cmp::Reverse(super::waited::priority_of(&p.key)));
}

/// What was handed to the lane made in play since the last time and is still
/// left for it, in its order. Not among them: what `REVIVE_SKIP_PIPELINES`
/// leaves out, and (`struck`) what the driver's compiler crashed on once
/// ([`strikes`]), which its first draw tries again rather than this lane.
/// Ahead of them what is foreseen of those drawn since ([`DRAWN_NOW`]): the
/// title may draw with it any moment.
fn take_handed(drawn_shaders: &FxHashSet<usize>, struck: &FxHashSet<String>) -> Vec<Arc<Pending>> {
    let mut jobs = std::mem::take(&mut *PLAY_HANDED.lock());
    jobs.retain(|p| lane_takes(p, struck));
    play_order(&mut jobs, drawn_shaders);
    let drawn = std::mem::take(&mut *DRAWN_NOW.lock());
    let mut first: Vec<_> = drawn.iter().filter_map(|p| p.foreseen()).map(shared).collect();
    // Not left out for being in the lane already: it stands far back there,
    // and is taken once, wherever it is met first ([`left_for_play`]).
    first.retain(|p| {
        p.play_listed.store(true, Ordering::Relaxed);
        lane_takes(p, struck)
    });
    first.append(&mut jobs);
    first
}

/// Whether the lane made in play may make `p` ([`take_handed`]).
fn lane_takes(p: &Pending, struck: &FxHashSet<String>) -> bool {
    left_for_play(p)
        && !p.shaders.is_empty()
        && super::skipped_shader(&p.shaders).is_none()
        && !struck.contains(&p.key)
}

/// How many workers the lane made in play has at once: a sixth of the
/// logical processors, 1 to 3, and one fewer than there are (`workers`) where
/// there is more than one, so that one is always free for a pipeline a draw
/// asks for.
///
/// The share is the in-play cap of `ByBogdy/victory-bogdy` v2.4.0
/// (`in_world_worker_cap`, after MiniXS #501; GPL-3.0-or-later): there for
/// every pipeline made in play, here for this lane alone.
fn play_workers_for(logical: usize, workers: usize) -> usize {
    (logical / 6).clamp(1, 3).min(workers.saturating_sub(1).max(1))
}

/// How long after the title's render phases are built the lane made in play
/// opens: the world's first seconds stream and make the most themselves.
const PLAY_SETTLE: Duration = Duration::from_secs(30);

/// Whether the world is in play for the lane: [`PLAY_SETTLE`] after the
/// render phases were built, or, where nothing says that they are
/// ([`PHASES_HOOKED`]), as long after the hold as a world's load may take.
fn play_opens(phases_done_for: Option<Duration>, hold_over_for: Option<Duration>) -> bool {
    hold_over_for.is_some_and(|over| {
        phases_done_for.is_some_and(|done| done >= PLAY_SETTLE) || over >= Duration::from_millis(WORLD_LOAD_WINDOW_MS)
    })
}

/// The lane made in play ends for this run with less than this free on the
/// disk the blobs are kept on: those of the whole list are several GB.
const PLAY_DISK_FLOOR_BYTES: u64 = 8 << 30;

/// What the disk under `dir` has free, if it is told.
fn disk_free(dir: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: a NUL-terminated path and a valid output; the others are not asked for.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

/// Why the lane made in play takes no more pipelines in this run, if so.
fn play_ends(compiler_crashes: u64, disk_free: Option<u64>) -> Option<&'static str> {
    if compiler_crashes != 0 {
        // Each crash leaves a worker asleep in the driver, and past
        // `MAX_GUARD_REPLACEMENTS` the run is ended: no second one is risked
        // for a pipeline nothing asks for.
        return Some("the driver's compiler crashed in this run");
    }
    disk_free
        .is_some_and(|free| free < PLAY_DISK_FLOOR_BYTES)
        .then_some("the disk the blobs are kept on is nearly full")
}

/// Makes the never-drawn graphics pipelines in play
/// (`REVIVE_WARM_BACKGROUND=auto`), for their blobs on disk and the
/// driver's own cache, so that a first draw takes its pipeline from there in
/// milliseconds and does not stand for the driver's compile. Runs on the
/// thread that queued the listed ones ([`listed`]) and returns when the lane
/// ends.
///
/// From [`play_opens`] on the workers take them ([`Queue::pop_play`]) while no
/// other pipeline is queued, made or waited for ([`others_wanted`]), at most
/// [`play_workers_for`] at once and at the lowest priority
/// ([`lowest_priority_for_class`]). The host pipeline is released once made
/// ([`Pending::make_with`]), its shaders' translations with it ([`Passing`]).
/// A draw that asks for the one being made raises its worker as any other
/// ([`boost_maker`]). Paused while the Windows commit headroom is below the
/// drawn pipelines' floor ([`refresh_drawn_commit_guard`]), ended by
/// [`play_ends`] and at the title's end ([`end_play_lane`]).
///
/// What is left is made in a later run: the warm manifest names those that
/// have a blob (`super::manifest`), and [`listed`] hands those on no more.
///
/// `last` is made after all the others: what is foreseen of the listed ones
/// no draw asked for ([`Pending::foreseen`]).
fn play_lane(drawn_shaders: &FxHashSet<usize>, mut last: Vec<Arc<Pending>>) {
    /// Between two looks at the lane: how soon it goes on after a pause.
    const TICK: Duration = Duration::from_millis(250);
    const IDLE_TICK: Duration = Duration::from_secs(1);
    const COMMIT_EVERY: Duration = Duration::from_secs(5);
    const DISK_EVERY: Duration = Duration::from_secs(30);
    const SAY_EVERY: Duration = Duration::from_secs(60);
    let Some(dir) = super::blobs::entries_dir() else {
        tracing::info!("pipelines in play: none are made in the background, their blobs are not kept on disk");
        end_lane();
        return;
    };
    let (mut phases_done, mut hold_over) = (None, None);
    loop {
        if PLAY_ENDED.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        if phases_done.is_none() && PHASES_DONE.load(Ordering::Relaxed) {
            phases_done = Some(now);
        }
        if hold_over.is_none() && !HOLD.load(Ordering::Relaxed) {
            hold_over = Some(now);
        }
        if play_opens(phases_done.map(|at| now - at), hold_over.map(|at| now - at)) {
            break;
        }
        std::thread::sleep(IDLE_TICK);
    }
    let struck = strikes();
    let mut fresh = take_handed(drawn_shaders, &struck);
    last.retain(|p| lane_takes(p, &struck));
    play_order(&mut last, drawn_shaders);
    fresh.append(&mut last);
    let mut of = fresh.len();
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let cap = play_workers_for(logical, STEADY_WORKERS.load(Ordering::Relaxed));
    let began = Instant::now();
    tracing::info!(
        pipelines = of,
        workers = cap,
        crashed_the_compiler_once = struck.len(),
        "pipelines in play: those no draw asked for yet are made in the background (REVIVE_WARM_BACKGROUND=auto)"
    );
    let (mut said, mut said_done, mut all_made) = (began, 0, false);
    let (mut commit_at, mut disk_at): (Option<Instant>, Option<Instant>) = (None, None);
    let mut free = None;
    loop {
        if commit_at.is_none_or(|at| at.elapsed() >= COMMIT_EVERY) {
            commit_at = Some(Instant::now());
            refresh_drawn_commit_guard();
        }
        if disk_at.is_none_or(|at| at.elapsed() >= DISK_EVERY) {
            disk_at = Some(Instant::now());
            free = disk_free(dir);
        }
        let ends = play_ends(GUARD_CAUGHT.load(Ordering::Relaxed), free);
        let low = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
        let left = {
            let mut queue = QUEUE.lock();
            if PLAY_ENDED.load(Ordering::Relaxed) {
                return;
            }
            // One the title creates in play is likely drawn soon: ahead of the rest.
            for p in fresh.drain(..).rev() {
                queue.play.push_front(p);
            }
            queue.play_cap = if low || ends.is_some() { 0 } else { cap };
            // Paused ([`back_off_play`]): the workers are woken again at the
            // first tick after the pause.
            if !others_wanted() && !play_paused() {
                for _ in 0..queue.play_cap.saturating_sub(queue.play_making).min(queue.play.len()) {
                    AVAILABLE.notify_one();
                }
            }
            queue.play.len() + queue.play_making
        };
        let done = of.saturating_sub(left);
        let s = began.elapsed().as_secs();
        if let Some(why) = ends {
            end_lane();
            tracing::info!(done, left, s, "pipelines in play: no more are made in the background in this run, {why}");
            return;
        }
        if left == 0 && !all_made {
            all_made = true;
            tracing::info!(done, s, "pipelines in play: all made in the background");
        } else if !all_made && said.elapsed() >= SAY_EVERY && done != said_done {
            (said, said_done) = (Instant::now(), done);
            tracing::info!(done, left, s, paused_for_memory = low, "pipelines in play: made in the background so far");
        }
        std::thread::sleep(if left == 0 { IDLE_TICK } else { TICK });
        fresh = take_handed(drawn_shaders, &struck);
        of += fresh.len();
    }
}

/// Hands out no more of the lane made in play in this run.
fn end_lane() {
    PLAY_ENDED.store(true, Ordering::Relaxed);
    let left = {
        let mut queue = QUEUE.lock();
        queue.play_cap = 0;
        std::mem::take(&mut queue.play)
    };
    drop(left);
    PLAY_HANDED.lock().clear();
    DRAWN_NOW.lock().clear();
}

/// At the title's end (`super::save_pipeline_cache`), before the blobs'
/// writer is waited for: no more of the lane made in play, and a moment for
/// those in the making to hand over their blobs. What is not made is made in
/// a later run.
pub(super) fn end_play_lane() {
    const AT_MOST: Duration = Duration::from_millis(500);
    end_lane();
    let began = Instant::now();
    while QUEUE.lock().play_making != 0 && began.elapsed() < AT_MOST {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What one worker makes pipelines of the lane made in play from: a shader
/// translated already as it is, any other as a copy whose translation is let
/// go with it (`Shader::unkept`). A shader keeps its translation for the
/// whole run, hundreds of kilobytes for some, and nothing may ever draw with
/// these. The copies of the last pipeline are kept for the next
/// ([`play_order`]).
#[derive(Default)]
struct Passing {
    /// Each shader and its copy.
    copies: Vec<(Arc<Shader>, Arc<Shader>)>,
}

impl Passing {
    /// What to make a pipeline of `shaders` from; copies of any not among
    /// them are let go.
    fn of(&mut self, shaders: &[Arc<Shader>]) -> Vec<Arc<Shader>> {
        self.copies.retain(|(of, copy)| {
            let again = shaders.iter().any(|s| Arc::ptr_eq(s, of));
            if !again {
                copy.let_go();
            }
            again
        });
        shaders
            .iter()
            .map(|s| {
                if let Some((_, copy)) = self.copies.iter().find(|(of, _)| Arc::ptr_eq(s, of)) {
                    return copy.clone();
                }
                let Some(copy) = s.unkept() else { return s.clone() };
                self.copies.push((s.clone(), copy.clone()));
                copy
            })
            .collect()
    }

    /// After a pipeline: a shader that does not translate is so for good, and
    /// said once.
    fn settle(&self) {
        for (of, copy) in &self.copies {
            of.fails_as(copy);
        }
    }
}

/// How many workers make pipelines: three quarters of the logical
/// processors, 2 to 24. A worker is busy for the whole of a compile (the
/// driver's compiler runs on the calling thread), and the whole set is
/// made while the title stands at its menu ([`holding_input`]), where it
/// has little to do itself. On a 32-thread PC (16 cores) the
/// driver's compiles run side by side, at a cost each: the 176 compute
/// pipelines over 0.2 s that one run made one or two at a time took 344 s
/// there, 427 s with eight in flight (1.24 times as long each)
/// and 710 s with 24 (an offline warm of that time on an empty cache, our
/// translation on the same threads, 2.06 times): 8 / 1.24 = 6.5 and
/// 24 / 2.06 = 11.7 compiles' worth at once. Offline, 32 threads made the
/// 83,579 listed pipelines anew in 253 s.
///
/// Fewer on a PC with less memory ([`default_workers_for`]), and more
/// while the title is held at its menu ([`hold_workers_for`]): the second
/// count, of which those past the first leave when the hold ends.
/// On AMD the count in play is capped at 8: the driver's compiler (amdxc64)
/// crashes under parallel load (issue #208); a crash is caught and that
/// pipeline left out (`REVIVE_COMPILER_GUARD`). The
/// hold's count is not: a first start from nothing took 14.7 minutes with 8
/// and 6.4 with 16 on a 16-thread Ryzen with an RX 9070 XT, one caught crash
/// in each (2026-12-07). An explicit
/// `REVIVE_PRELOAD_THREADS` (or `REVIVE_PRELOAD_CPU`) value still wins:
/// `low`, `medium`, `high`, `max` or a number.
fn worker_count() -> (usize, usize) {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let ram_gib = total_ram_gib();
    let default = default_workers_for(logical, ram_gib);
    let env_val = std::env::var("REVIVE_PRELOAD_THREADS")
        .or_else(|_| std::env::var("REVIVE_PRELOAD_CPU"))
        .ok();
    let asked = match env_val.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("low") => Some((logical / 4).max(1)),
        Some("medium" | "med") => Some((logical / 2).max(2)),
        Some("high") => Some((logical * 3 / 4).clamp(2, BOOSTABLE)),
        Some("max" | "full") => Some(logical.clamp(2, BOOSTABLE)),
        Some(n) => n.parse::<usize>().ok().map(|v| v.clamp(1, BOOSTABLE)),
        None => None,
    };
    let (mut workers, mut while_held) = match asked {
        Some(n) => (n, n),
        None => (default, hold_workers_for(logical, ram_gib)),
    };
    if asked.is_none() && amd_host() {
        let play_cap = if logical <= 16 { 6 } else { 8 };
        workers = workers.min(play_cap);
        while_held = while_held.min(12).max(workers);
        tracing::info!(
            workers,
            while_held,
            logical,
            "host pipeline workers: AMD default capped at {play_cap} in play and <= 12 while held (amdxc64 contention/crashes, issue #208); REVIVE_PRELOAD_THREADS wins"
        );
    } else if asked.is_none() && nvidia_host() {
        // NVIDIA's compiler (`nvwgf2umx.dll` / `ptxas`) has a larger per-thread
        // memory footprint; keep hold-phase workers within the steady RAM cap
        // (and <= 12) by default to avoid commit exhaustion / driver hangs.
        let cap = memory_cap(ram_gib).min(12);
        workers = workers.min(cap);
        while_held = while_held.min(cap).max(workers);
        tracing::info!(
            workers,
            while_held,
            logical,
            "host pipeline workers: NVIDIA default capped within steady RAM limit (<= 12); REVIVE_PRELOAD_THREADS wins"
        );
    }
    tracing::info!(workers, while_held, logical, ram_gib = ?ram_gib, "host pipeline workers: started");
    (workers, while_held)
}

/// Installed physical RAM in GiB (rounded down), or `None` if unavailable.
fn total_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: `dwLength` is initialized to the struct's exact size.
    if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 && mem.ullTotalPhys > 0 {
        Some(mem.ullTotalPhys >> 30)
    } else {
        None
    }
}

/// Default steady-state pipeline compiler worker count: one per physical core
/// (assuming 2-way SMT) up to 8, bounded by physical RAM so in-play background
/// compiles never starve the title or OS.
fn default_workers_for(logical: usize, ram_gib: Option<u64>) -> usize {
    let cpu_target = (logical / 2).clamp(2, 8);
    cpu_target.min(memory_cap(ram_gib)).max(2)
}

/// Steady-state memory-derived worker limit: reserves 6 GiB for OS + title
/// and allows ~1 concurrent compiler worker per 2 GiB of remaining RAM.
fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) => (gb.saturating_sub(6) / 2).clamp(2, BOOSTABLE as u64) as usize,
        None => 8,
    }
}

/// How many workers make pipelines while the title is held at its menu
/// ([`holding_input`]): one compiler worker per physical core (assuming 2-way
/// SMT), capped at 16 and by [`hold_memory_cap`]. Past physical-core count,
/// driver LLVM/PTX compilers contend on shared execution ports, L3 cache, and
/// CRT heap locks while multiplying transient RAM commit and stalling the OS.
fn hold_workers_for(logical: usize, ram_gib: Option<u64>) -> usize {
    let cpu_hold = if logical > 4 {
        (logical / 2).clamp(2, 16)
    } else {
        logical.saturating_sub(1).clamp(2, 4)
    };
    cpu_hold.min(hold_memory_cap(ram_gib)).max(default_workers_for(logical, ram_gib))
}

/// [`memory_cap`] while the title is held at its menu: reserves 4 GiB for OS
/// and menu and allows ~3 workers per 4 GiB (~1.33 GiB each) of remaining RAM.
fn hold_memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) => (gb.saturating_sub(4).saturating_mul(3) / 4).clamp(2, BOOSTABLE as u64) as usize,
        None => 12,
    }
}

/// Whether worker `index` leaves: one of those only the hold has
/// ([`hold_workers_for`]), once the hold is over.
fn leaves(index: usize, steady: usize, holding: bool) -> bool {
    index >= steady && !holding
}

/// The pipeline workers' stack size, if not the default (2 MiB).
///
/// The host driver compiles on these threads: under Wine, vkd3d-proton's
/// DXIL to SPIR-V translation recurses deep enough to pass 2 MiB on some of
/// the title's programs (taken from the Darner fork, `0a7cc751e`).
/// `REVIVE_WORKER_STACK_MB=<n>` sets it (`0`: the default); unset, 64 MiB
/// under Wine, the default elsewhere. Reserved, not committed: it costs
/// address space, not memory.
fn worker_stack() -> Option<usize> {
    let mb = std::env::var("REVIVE_WORKER_STACK_MB").ok().and_then(|v| v.trim().parse::<usize>().ok());
    match mb {
        Some(0) => None,
        Some(mb) => Some(mb.min(1024) << 20),
        None => crate::host::on_wine().then_some(64 << 20),
    }
}

/// The workers that stay once the hold is over ([`worker_count`]).
static STEADY_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        guard_start();
        let (steady, while_held) = worker_count();
        STEADY_WORKERS.store(steady, Ordering::Relaxed);
        #[cfg(all(windows, target_arch = "x86_64"))]
        let plan = affinity::plan(while_held);
        for index in 0..while_held {
            running |= spawn_worker_slot(Some(HoldRole {
                index,
                steady,
                #[cfg(all(windows, target_arch = "x86_64"))]
                mask: plan.get(index).copied(),
            }));
        }
        running
    })
}

/// Whether the workers run at normal priority while the title is held at
/// its menu ([`holding_input`]), and below normal only from then on.
/// `REVIVE_PIPELINE_HOLD_PRIORITY=normal|below`.
fn raise_in_hold() -> bool {
    static RAISE: OnceLock<bool> = OnceLock::new();
    *RAISE.get_or_init(|| parse_raise_in_hold(std::env::var("REVIVE_PIPELINE_HOLD_PRIORITY").ok().as_deref()))
}

fn parse_raise_in_hold(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("normal" | "1") => true,
        Some("below" | "below_normal" | "0") => false,
        _ => RAISE_IN_HOLD_DEFAULT,
    }
}

const RAISE_IN_HOLD_DEFAULT: bool = false;

/// Whether a worker runs at normal priority for the pipeline it makes next.
fn raised_now(holding: bool, raise_in_hold: bool) -> bool {
    holding && raise_in_hold
}

/// Workers a waiting thread can raise ([`boost_maker`]); any past these
/// keep their own priority throughout.
const BOOSTABLE: usize = 64;

/// Each worker's thread, duplicated with only the rights to set and read
/// its priority ([`register_worker`]); 0 before it starts or if that
/// failed. Never closed: a waiter may hold one it just read, and a closed
/// handle's value can be reused for another object; a thread that left
/// keeps a valid handle its priority calls fail on.
static WORKER_HANDLES: [AtomicUsize; BOOSTABLE] = [const { AtomicUsize::new(0) }; BOOSTABLE];

/// Boost state per worker in [`BOOSTED`]: unboosted, provisionally
/// checking ownership under [`PRIORITY_LOCKS`], or raised to normal priority.
/// Separating `BOOST_CHECKING` from `BOOST_RAISED` keeps `after_made`
/// lock-free when unboosted without letting a stale waiter's provisional
/// check make a live waiter (or `boost_on_pop`) skip raising on its
/// lock-free fast path.
const BOOST_NONE: u8 = 0;
const BOOST_CHECKING: u8 = 1;
const BOOST_RAISED: u8 = 2;

/// Workers raised to normal priority by a thread waiting for the pipeline
/// they make ([`boost_maker`]), until they set themselves back
/// ([`after_made`]). Set and cleared only under the worker's lock
/// ([`PRIORITY_LOCKS`]); read without it only to skip taking it.
static BOOSTED: [AtomicU8; BOOSTABLE] = [const { AtomicU8::new(BOOST_NONE) }; BOOSTABLE];

/// Taken around each change of worker `i`'s priority and of its mark in
/// [`BOOSTED`], by the worker and by the threads that raise it: every
/// priority call on one worker is ordered by it, so a worker never sets
/// itself back over a raise it has not seen, and a raise never lands after
/// the worker is done with the pipeline it was for. Not taken by a worker
/// whose priority stays as it knows it, nor by a waiter that finds it marked.
static PRIORITY_LOCKS: [Mutex<()>; BOOSTABLE] = [const { Mutex::new(()) }; BOOSTABLE];

/// Worker `i`'s id in [`Pending::maker`]: its index plus one.
fn worker_id(i: usize) -> u32 {
    u32::try_from(i + 1).unwrap_or(u32::MAX)
}

/// Background thread priority to use for a given Windows process priority class
/// so pipeline compiler/writer threads always yield cleanly to normal desktop
/// apps (base priority 8). Inside `HIGH_PRIORITY_CLASS` (base 13), `BELOW_NORMAL`
/// is 12 and `LOWEST` is 11 — both still above Explorer/browsers/Discord — so
/// `THREAD_PRIORITY_IDLE` (priority 1) is the only level that yields to them.
fn low_thread_priority_for_class(priority_class: u32) -> i32 {
    use windows_sys::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS, REALTIME_PRIORITY_CLASS, THREAD_PRIORITY_BELOW_NORMAL,
        THREAD_PRIORITY_IDLE, THREAD_PRIORITY_LOWEST,
    };
    match priority_class {
        HIGH_PRIORITY_CLASS | REALTIME_PRIORITY_CLASS => THREAD_PRIORITY_IDLE,
        ABOVE_NORMAL_PRIORITY_CLASS => THREAD_PRIORITY_LOWEST,
        _ => THREAD_PRIORITY_BELOW_NORMAL,
    }
}

/// Cached low priority for background pipeline compilation and cache writer
/// threads, adapted to this process's Windows priority class.
fn low_background_priority() -> i32 {
    static PRIORITY: OnceLock<i32> = OnceLock::new();
    *PRIORITY.get_or_init(|| {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetPriorityClass};
        // SAFETY: plain query on our own process pseudo-handle.
        let class = unsafe { GetPriorityClass(GetCurrentProcess()) };
        low_thread_priority_for_class(class)
    })
}

/// Lowers the calling background thread (pipeline pre-translation, listing,
/// blob/shader cache writers) below normal desktop priority.
pub(crate) fn lower_background_thread_priority() -> bool {
    set_own_thread_priority(false)
}

/// Sets the calling worker's own priority: normal, or low background priority
/// ([`low_background_priority`]). Whether it was set.
fn set_own_thread_priority(normal: bool) -> bool {
    use windows_sys::Win32::System::Threading::THREAD_PRIORITY_NORMAL;
    set_own_thread_priority_to(if normal { THREAD_PRIORITY_NORMAL } else { low_background_priority() })
}

/// Sets the calling worker's own priority to `priority`. Whether it was set.
fn set_own_thread_priority_to(priority: i32) -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // SAFETY: a plain call on our own thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) != 0 }
}

/// The priority a worker is raised to while a draw waits for the pipeline
/// it makes ([`boost_on_pop`], [`boost_maker`]): `REVIVE_WAIT_BOOST=above`
/// (or `1`) or `highest` (or `2`) lifts it over the title's own raised
/// threads, which at normal can still keep it off a processor while the
/// render thread waits on it; unset, `normal` or anything else: normal, as
/// before. Only for a waiter: hold-phase work stays at normal
/// ([`raise_in_hold`]). Read once. Ported from MrEikka/jaxe 22318a8
/// (GPL-3.0-or-later), its `JAXE_WAIT_BOOST`, jaxe's take on victory-bogdy
/// V2.4's boost of the threads the title waits for (GPL-3.0-or-later).
fn wait_boost_priority() -> i32 {
    static PRIORITY: OnceLock<i32> = OnceLock::new();
    *PRIORITY.get_or_init(|| {
        let raw = std::env::var("REVIVE_WAIT_BOOST").ok();
        let priority = parse_wait_boost(raw.as_deref());
        if raw.is_some() {
            tracing::info!(priority, "pipeline worker priority while a draw waits (REVIVE_WAIT_BOOST)");
        }
        priority
    })
}

/// [`wait_boost_priority`] from the setting's value.
fn parse_wait_boost(value: Option<&str>) -> i32 {
    use windows_sys::Win32::System::Threading::{
        THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
    };
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("above" | "above_normal" | "1") => THREAD_PRIORITY_ABOVE_NORMAL,
        Some("highest" | "2") => THREAD_PRIORITY_HIGHEST,
        _ => THREAD_PRIORITY_NORMAL,
    }
}

/// The priority a worker makes a pipeline of the lane made in play at, for
/// the process's priority class: the lowest of a normal class's levels, and
/// under a raised class the idle one ([`low_thread_priority_for_class`]).
/// Not the idle one under a normal class: a thread there can stand for
/// seconds on a busy PC, in the middle of a compile and with whatever lock of
/// the driver it holds.
fn lowest_priority_for_class(priority_class: u32) -> i32 {
    use windows_sys::Win32::System::Threading::THREAD_PRIORITY_LOWEST;
    low_thread_priority_for_class(priority_class).min(THREAD_PRIORITY_LOWEST)
}

/// Sets the calling worker's priority for a pipeline of the lane made in play
/// ([`lowest_priority_for_class`]).
fn set_own_lowest_priority() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, GetPriorityClass, SetThreadPriority};
    static PRIORITY: OnceLock<i32> = OnceLock::new();
    // SAFETY: plain calls on our own process's and thread's pseudo handles.
    unsafe {
        let priority = *PRIORITY.get_or_init(|| lowest_priority_for_class(GetPriorityClass(GetCurrentProcess())));
        SetThreadPriority(GetCurrentThread(), priority);
    }
}

/// Sets a worker's own priority to the lowest (`set`) for a pipeline of the
/// lane made in play it just took, unless a draw asked for that since and
/// raised it (`mark`), under its lock (`lock`) as [`set_own_priority`]. The
/// worker sets its usual one again right after that pipeline.
fn lower_for_play(lock: &Mutex<()>, mark: &AtomicU8, set: impl FnOnce()) {
    let _held = lock.lock();
    if mark.load(Ordering::Relaxed) != BOOST_RAISED {
        set();
    }
}

/// Keeps worker `i`'s thread handle for [`boost_maker`] (on the worker's own thread).
/// Complementary background CPU Sets are deferred until menu hold finishes so
/// hold-phase compiles saturate all host CCDs/cores.
fn register_worker(i: usize) {
    if !holding_input() {
        crate::host::background_thread();
    }
    use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
    };
    let Some(slot) = WORKER_HANDLES.get(i) else { return };
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: duplicates this thread's pseudo handle into a real one, for
    // this process, with no options.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut handle,
            THREAD_SET_LIMITED_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            0,
        )
    } != 0;
    if duplicated {
        slot.store(handle as usize, Ordering::Release);
    } else {
        tracing::debug!(worker = i, "host pipeline workers: no handle to raise one by, waits on it are not boosted");
    }
}

/// The worker a thread waiting for a pipeline raises: the one making it
/// (`maker`, its index plus one, [`Pending::maker`]), unless it is made or
/// past [`BOOSTABLE`].
fn boost_target(maker: u32, made: bool) -> Option<usize> {
    let i = usize::try_from(maker).ok()?.checked_sub(1)?;
    (!made && i < BOOSTABLE).then_some(i)
}

/// Raises a worker (`raise`) and marks it raised (`mark`), under its lock
/// (`lock`), if it is not marked yet and still makes the pipeline the raise
/// is for (`still_making`): whether it raised it. A `raise` that fails
/// (false) leaves it unmarked. Once at most, never retried: the worker
/// clears the mark and sets itself back only under the same lock
/// ([`after_made`], [`set_own_priority`]), so no raise lands unmarked after
/// it set itself back, and none outlasts the pipeline it was for.
///
/// `BOOST_CHECKING` is stored before `still_making` looks, as the worker
/// gives the pipeline up ([`Making`]) before it looks at the mark
/// ([`after_made`]), all sequentially consistent: either the worker sees
/// `!= BOOST_NONE` and waits for the lock to clear it, or `still_making`
/// sees the pipeline given up and the mark returns to `BOOST_NONE` with no
/// raise. Because the lock-free fast path only skips on `BOOST_RAISED`, a
/// stale waiter checking an already-finished pipeline never causes a
/// concurrent live waiter or `boost_on_pop` to skip raising.
fn raise_marked(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    still_making: impl FnOnce() -> bool,
    raise: impl FnOnce() -> bool,
) -> bool {
    if mark.load(Ordering::Acquire) == BOOST_RAISED {
        return false;
    }
    let _held = lock.lock();
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return false;
    }
    mark.store(BOOST_CHECKING, Ordering::SeqCst);
    if still_making() && raise() {
        mark.store(BOOST_RAISED, Ordering::SeqCst);
        return true;
    }
    mark.store(BOOST_NONE, Ordering::SeqCst);
    false
}

/// A worker's priority as it knows it (`raised`, [`raised_now`]) after a
/// pipeline: forgotten if a waiter raised it meanwhile (`mark`), so the
/// worker sets it again before its next pipeline. Waiters only raise; only
/// the worker lowers itself. Its lock (`lock`) is taken only when
/// `mark != BOOST_NONE`.
fn after_made(lock: &Mutex<()>, mark: &AtomicU8, raised: Option<bool>) -> Option<bool> {
    if mark.load(Ordering::SeqCst) == BOOST_NONE {
        return raised;
    }
    let _held = lock.lock();
    if mark.swap(BOOST_NONE, Ordering::SeqCst) == BOOST_RAISED { None } else { raised }
}

/// Sets a worker's own priority (`set`, normal if true) to `want` for its
/// next pipeline, unless it has it already as it knows it (`raised`), or a
/// waiter raised it (`mark`): raised, it stays so until [`after_made`].
/// The priority it knows then. Under its lock (`lock`) only to change it,
/// so no waiter's raise falls between the look at the mark and the change.
fn set_own_priority(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    raised: Option<bool>,
    want: bool,
    set: impl FnOnce(bool),
) -> Option<bool> {
    if raised == Some(want) {
        return raised;
    }
    let _held = lock.lock();
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return raised;
    }
    set(want);
    Some(want)
}

/// Raises a worker that just took `p` ([`Queue::pop`]) itself (`raise`), if
/// a draw asked for `p` before ([`ready`] marks the ask before it queues it,
/// under the queue's lock), or a list bound it ahead of its draw
/// ([`ask_ahead`] marks it under that lock too): whether it did
/// ([`raise_marked`]). A thread that waits for `p` and looks at its maker
/// later ([`boost_maker`]) finds it marked and leaves it.
///
/// One bound ahead is the draw's own pipeline a few calls early: left at
/// the workers' below-normal priority until the draw comes and raises it,
/// it would lose most of its head start at a busy area change, where the
/// title's thread made it at normal priority before.
fn boost_on_pop(lock: &Mutex<()>, mark: &AtomicU8, p: &Pending, raise: impl FnOnce() -> bool) -> bool {
    p.wanted() && raise_marked(lock, mark, || true, raise)
}

/// Raises the worker making `p` (`raise`, given its index), through its
/// lock and mark in `locks` and `marks` ([`raise_marked`]): whether it did.
/// Its maker is looked at again under the lock, so a worker that finished
/// `p` or gave it up to another meanwhile is left as it is.
fn boost_maker_in(p: &Pending, locks: &[Mutex<()>], marks: &[AtomicU8], raise: impl FnOnce(usize) -> bool) -> bool {
    let target = || boost_target(p.maker.load(Ordering::SeqCst), p.made.get().is_some());
    let Some(i) = target() else { return false };
    let (Some(lock), Some(mark)) = (locks.get(i), marks.get(i)) else { return false };
    raise_marked(lock, mark, || target() == Some(i), || raise(i))
}

/// Raises the worker making `p` for a bind or a wait, returning whether it
/// did so. A below-normal worker is otherwise preempted by the title's own
/// threads while the title's render thread waits on it (priority
/// inversion). Once per worker until it sets itself back ([`after_made`]);
/// never one that is done with `p` ([`boost_maker_in`]).
fn boost_maker(p: &Pending) -> bool {
    let raised = boost_maker_in(p, &PRIORITY_LOCKS, &BOOSTED, |i| {
        let handle = WORKER_HANDLES[i].load(Ordering::Acquire);
        // SAFETY: a handle of ours with the right to set the priority, never closed.
        if handle == 0 {
            return false;
        }
        let ok = unsafe {
            use windows_sys::Win32::System::Threading::SetThreadPriority;
            SetThreadPriority(handle as windows_sys::Win32::Foundation::HANDLE, wait_boost_priority()) != 0
        };
        if ok {
            crate::host::clear_background_thread_handle(handle as *mut std::ffi::c_void);
        }
        ok
    });
    if raised {
        BOOSTS.fetch_add(1, Ordering::Relaxed);
    }
    raised
}

/// Successful raises at pop, bind or wait since the start.
static BOOSTS: AtomicU64 = AtomicU64::new(0);

/// Gives up a pipeline's maker (`slot`, [`Pending::maker`]) when the worker
/// whose id it holds (`id`, [`worker_id`]) is done with it, however
/// [`Pending::make`] ends. Left to another worker that took it since: one
/// released unasked ([`Pending::release_if_unasked`]) can be asked for,
/// queued and taken again before the worker that released it gets here.
struct Making<'a> {
    slot: &'a AtomicU32,
    id: u32,
}

impl<'a> Making<'a> {
    fn new(slot: &'a AtomicU32, id: u32) -> Self {
        Self { slot, id }
    }
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        // Sequentially consistent, before the worker looks at its mark
        // ([`raise_marked`]).
        let _ = self.slot.compare_exchange(self.id, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Starts one pipeline worker. A worker the driver's compiler crashes under
/// never returns (see [`guard_start`]): `lost` replaces it with one of
/// these.
fn spawn_worker() -> bool {
    spawn_worker_slot(None)
}

#[derive(Clone, Copy)]
struct HoldRole {
    index: usize,
    steady: usize,
    #[cfg(all(windows, target_arch = "x86_64"))]
    mask: Option<usize>,
}

fn spawn_worker_slot(hold_role: Option<HoldRole>) -> bool {
    let slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    let mut builder = std::thread::Builder::new().name(format!("vx-pipelines-{slot}"));
    if let Some(stack) = worker_stack() {
        builder = builder.stack_size(stack);
    }
    let spawned = builder.spawn(move || {
        WORKER_SLOT.set(slot);
        register_worker(slot);
        // Its lock and mark ([`PRIORITY_LOCKS`], [`BOOSTED`]); a worker past
        // them (a replacement for one the compiler crashed under, [`lost`])
        // has its own, which no waiter raises by.
        let spare = (Mutex::new(()), AtomicU8::new(BOOST_NONE));
        let (lock, mark) = match (PRIORITY_LOCKS.get(slot), BOOSTED.get(slot)) {
            (Some(lock), Some(mark)) => (lock, mark),
            _ => (&spare.0, &spare.1),
        };
        #[cfg(all(windows, target_arch = "x86_64"))]
        let mask = hold_role
            .and_then(|role| role.mask)
            .filter(|_| affinity::unrestricted_thread());
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        let mask = None;
        let mut raised: Option<bool> = None;
        let mut pinned_bg = !holding_input();
        let mut passing = Passing::default();
        loop {
            let holding = holding_input();
            if let Some(role) = hold_role
                && leaves(role.index, role.steady, holding)
            {
                // Its shaders are no longer being compiled by it.
                QUEUE.lock().done(slot);
                WORKERS.fetch_sub(1, Ordering::Relaxed);
                return;
            }
            if !holding && !pinned_bg {
                crate::host::background_thread();
                pinned_bg = true;
            }
            let asked = Instant::now();
            let (p, in_play_lane) = next(slot);
            // A draw asked for it before this worker took it: raised from the
            // start (and unpinned to use all cores), set back after it ([`after_made`]).
            if boost_on_pop(lock, mark, &p, || {
                crate::host::clear_background_thread();
                set_own_thread_priority_to(wait_boost_priority())
            }) {
                BOOSTS.fetch_add(1, Ordering::Relaxed);
            }
            let want = raised_now(holding_input(), raise_in_hold());
            let mut set = |normal: bool| {
                if normal {
                    crate::host::clear_background_thread();
                } else if !holding_input() {
                    crate::host::background_thread();
                    pinned_bg = true;
                }
                set_own_thread_priority(normal);
            };
            if in_play_lane {
                lower_for_play(lock, mark, set_own_lowest_priority);
            } else {
                raised = set_own_priority(lock, mark, raised, want, &mut set);
            }
            let began = Instant::now();
            BUSY.fetch_add(1, Ordering::Relaxed);
            {
                // Cleared however `make` ends: no stale maker for a waiter
                // to raise. If the compiler crashes in here this thread never
                // returns: `lost` accounts for what follows for it.
                let _making = Making::new(&p.maker, worker_id(slot));
                let _compile = Compile::begin(slot, &p);
                if in_play_lane {
                    p.make_with(&passing.of(&p.shaders), mask, true);
                    passing.settle();
                } else {
                    p.make(mask);
                }
            }
            BUSY.fetch_sub(1, Ordering::Relaxed);
            // Raised by a waiter: only the worker sets itself back, at its
            // next pipeline ([`after_made`]).
            raised = after_made(lock, mark, raised);
            if in_play_lane {
                // Its usual priority before it looks at the queue again: what
                // it finds there may be a pipeline a draw asks for.
                raised = set_own_priority(lock, mark, None, want, &mut set);
            }
            let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
            WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
            WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
            left_worker(&p);
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "host pipeline workers: one not started");
        false
    } else {
        WORKERS.fetch_add(1, Ordering::Relaxed);
        true
    }
}
/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The most pipelines waiting at once since the start: never reset, unlike
/// [`PEAK`] ([`say_drained`]); said when the hold ends ([`progress`]).
static HOLD_PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            asked_ahead_at_bind = ASKED_AHEAD.load(Ordering::Relaxed),
            worker_boosts_at_bind = BOOSTS_AT_BIND.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            skipped_compiler_crash_list = SKIPPED_BAD.load(Ordering::Relaxed),
            workers_lost_to_compiler_crashes = GUARD_CAUGHT.load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

/// Breakable-glass alpha prepass pixel shader that crashes AMD's `amdxc64`
/// shader compiler on RX 9060 XT / 9070 XT (RDNA 4). Left out on RX 9000 and
/// unknown AMD cards, while RX 6000 (RDNA 2) and RX 7000 (RDNA 3) cards
/// ([`GLASS_SAFE`]) compile and run it cleanly (fixing black/flickering car
/// glass; `vodka-rdna` `b1a7f0e2` & `iceboerg00/larp-amd` `amd-4.7`, GPL-3.0-or-later).
/// `REVIVE_AMD_GLASS_PREPASS=1` forces it on everywhere; `=0` leaves it out
/// on all AMD cards.
const AMD_GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";

/// Whether the AMD host is an RX 6000 or RX 7000 card (`crate::amdgen`),
/// which compiles the glass prepass without crashing `amdxc64`.
static GLASS_SAFE: AtomicBool = AtomicBool::new(false);

/// Records whether the AMD host safely compiles the breakable-glass prepass.
pub(crate) fn set_glass_safe(safe: bool) {
    GLASS_SAFE.store(safe, Ordering::Relaxed);
}

fn amd_glass_out_for(asked: Option<bool>, glass_safe: bool) -> bool {
    !asked.unwrap_or(glass_safe)
}

fn amd_glass_out() -> bool {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| match std::env::var("REVIVE_AMD_GLASS_PREPASS").ok().as_deref().map(str::trim) {
        Some("1" | "on" | "true" | "yes") => Some(true),
        Some("0" | "off" | "false" | "no") => Some(false),
        _ => None,
    });
    amd_glass_out_for(asked, GLASS_SAFE.load(Ordering::Relaxed))
}

/// Parses `REVIVE_LEAVE_OUT` hashes (with an optional `0x` prefix) and invalid entries.
fn parse_leave_out(value: Option<&str>) -> (Vec<String>, Vec<String>) {
    let mut hashes = Vec::new();
    let mut invalid = Vec::new();
    for raw in value.unwrap_or_default().split(',') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let hash = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token)
            .to_ascii_lowercase();
        if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            if !hashes.contains(&hash) {
                hashes.push(hash);
            }
        } else {
            invalid.push(token.to_owned());
        }
    }
    (hashes, invalid)
}

/// Shader hashes whose pipelines are skipped via `REVIVE_LEAVE_OUT=<hash>[,...]`.
fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let value = std::env::var("REVIVE_LEAVE_OUT").ok();
        let (hashes, invalid) = parse_leave_out(value.as_deref());
        if !invalid.is_empty() {
            tracing::warn!(
                invalid = ?invalid,
                valid = hashes.len(),
                "REVIVE_LEAVE_OUT ignored invalid shader hash entries"
            );
        }
        hashes
    })
}

/// Depth prepass pixel shader of car-lamp glass (`PS_AlphaPrepass`): kept by
/// default for 100% console draw parity (`0` dropped draws). Opt-in
/// `REVIVE_AMD_LAMP_PREPASS=0` skips it if car headlamps/taillamps sparkle
/// on Radeon cards under Windows D3D12 (Clancy & ButterCream finding).
const AMD_LAMP_PREPASS: &str = "3f1c61d954b46f31";

fn amd_lamp_left_out_for(keep: Option<bool>, _is_amd: bool, _on_wine: bool, has_lamp: bool) -> bool {
    has_lamp && !keep.unwrap_or(true)
}

fn amd_lamp_left_out(shaders: &[Arc<Shader>]) -> bool {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    let keep = *ASKED.get_or_init(|| {
        match std::env::var("REVIVE_AMD_LAMP_PREPASS")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("1" | "on" | "true" | "yes") => Some(true),
            Some("0" | "off" | "false" | "no") => Some(false),
            _ => None,
        }
    });
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    let is_amd = *IS_AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()));
    let has_lamp = shaders
        .iter()
        .any(|s| s.hash.eq_ignore_ascii_case(AMD_LAMP_PREPASS));
    amd_lamp_left_out_for(keep, is_amd, crate::host::on_wine(), has_lamp)
}

fn amd_glass_left_out(shaders: &[Arc<Shader>]) -> bool {
    if !amd_glass_out() {
        return false;
    }
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    let is_amd = *IS_AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()));
    is_amd && shaders.iter().any(|s| s.hash.eq_ignore_ascii_case(AMD_GLASS_PREPASS))
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    if !leave_out().is_empty() && shaders.iter().any(|s| leave_out().contains(&s.hash)) {
        return Some("named in REVIVE_LEAVE_OUT");
    }
    if amd_glass_left_out(shaders) {
        return Some("AMD amdxc64 breakable-glass prepass crash workaround (REVIVE_AMD_GLASS_PREPASS=1 keeps it)");
    }
    if amd_lamp_left_out(shaders) {
        return Some("AMD car-lamp glass depth prepass sparkle fix (REVIVE_AMD_LAMP_PREPASS=1 keeps it)");
    }
    None
}

/// Compiler crashes and hangs recorded by the runtime guard, one per line
/// (`warm-bad.txt` beside the pipeline blobs). Ported from RedHex's
/// `pipeline/known.rs`, from eikkapine/jaxe amd 09023980: recorded entries
/// use `<key> fp=<fingerprint> ...` so older binaries still see the key in
/// column one while translator updates retry them automatically; bare
/// `<key> ...` lines remain compatible and `#` begins a comment.
pub(crate) const WARM_BAD_FILE: &str = "warm-bad.txt";

/// Pipelines not made for being on the warm-bad list: the driver's compiler
/// crashed on them before.
static SKIPPED_BAD: AtomicU64 = AtomicU64::new(0);
/// Workers the driver's compiler crashed under and `lost` replaced.
static GUARD_CAUGHT: AtomicU64 = AtomicU64::new(0);

/// The keys of the pipelines the driver's compiler crashed or hung on.
/// Loaded on first use; `REVIVE_WARM_BAD=0` leaves the file unread.
static BAD_KEYS: Mutex<Option<FxHashSet<String>>> = Mutex::new(None);
/// Lock-free fast path for [`is_bad_key`]: once `BAD_KEYS` has been loaded and
/// is empty (the common case), skip locking `BAD_KEYS` on every PSO compile.
static BAD_KEYS_LOADED: AtomicBool = AtomicBool::new(false);
static HAS_BAD_KEYS: AtomicBool = AtomicBool::new(false);

/// Whether `warm-bad.txt` is ignored (`REVIVE_WARM_BAD=0`).
fn warm_bad_disabled() -> bool {
    std::env::var("REVIVE_WARM_BAD").is_ok_and(|v| v.trim() == "0")
}

/// Whether the host GPU is an AMD card (read-only use of the existing host
/// detector; `host.rs` is untouched by this lane).
fn amd_host() -> bool {
    static AMD: OnceLock<bool> = OnceLock::new();
    *AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()))
}

fn nvidia_host() -> bool {
    static NVIDIA: OnceLock<bool> = OnceLock::new();
    *NVIDIA.get_or_init(|| crate::host::host().is_some_and(|h| h.is_discrete_nvidia()))
}

/// What a warm-bad entry depends on besides the title: the translator with
/// its settings, the crate build, the host vendor and its driver's version.
/// A translator or driver update retries guarded pipelines automatically;
/// bare-key lines apply regardless.
fn warm_fingerprint() -> String {
    let mut h = blake3::Hasher::new();
    for source in vx_shader::sources() {
        h.update(&(source.len() as u64).to_le_bytes());
        h.update(source.as_bytes());
    }
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update(&[u8::from(amd_host())]);
    h.update(&driver_version().to_le_bytes());
    h.finalize().to_hex()[..16].to_owned()
}

/// The host adapter's user-mode driver version (DXGI's
/// `CheckInterfaceSupport`), 0 when it is not told.
fn driver_version() -> i64 {
    static VERSION: OnceLock<i64> = OnceLock::new();
    *VERSION.get_or_init(|| {
        use windows::Win32::Graphics::Dxgi::*;
        use windows::core::Interface;
        let Some(host) = crate::host::host() else {
            return 0;
        };
        // SAFETY: plain factory and adapter queries for a live device.
        unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()))
                .and_then(|adapter| adapter.CheckInterfaceSupport(&IDXGIDevice::IID))
                .unwrap_or(0)
        }
    })
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Formats a `warm-bad.txt` entry with the pipeline key in column one (so
/// older binaries still quarantine the key) and a tagged fingerprint so
/// translator updates retry it automatically.
fn format_bad_entry(key: &str, fingerprint: &str, reason: &str) -> String {
    if reason.is_empty() {
        format!("{key} fp={fingerprint}")
    } else {
        format!("{key} fp={fingerprint} {reason}")
    }
}

/// Pipeline keys from `warm-bad.txt` that apply to `fingerprint`.
///
/// Blank lines and `#` comments are ignored. Entries tagged with a
/// fingerprint (`<key> fp=<16-hex-fingerprint> ...`, or
/// `<16-hex-fingerprint> <32-hex-key> ...`) apply only when their
/// fingerprint matches `fingerprint`, so a translator update
/// automatically retries them. Legacy or manually added bare-key lines
/// (`<key> ...`) continue to apply regardless of fingerprint.
fn parse_bad_keys(text: &str, fingerprint: &str) -> FxHashSet<String> {
    let mut keys = FxHashSet::default();
    for line in text.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        if let Some(second) = parts.next() {
            if let Some(fp) = second.strip_prefix("fp=")
                && is_hex(fp, 16)
            {
                if fp == fingerprint {
                    keys.insert(first.to_owned());
                }
                continue;
            }
            if is_hex(first, 16) && is_hex(second, 32) {
                if first == fingerprint {
                    keys.insert(second.to_owned());
                }
                continue;
            }
        }
        keys.insert(first.to_owned());
    }
    keys
}

/// A first crash of `key`'s pipeline under `fingerprint`: a comment line, so
/// it leaves nothing out by itself ([`parse_bad_keys`] and older builds skip
/// `#` lines).
fn strike_line(key: &str, fingerprint: &str, shaders: &str) -> String {
    format!("# strike {key} fp={fingerprint} ended the compiler once: {shaders}")
}

/// Whether `listed` holds a strike for `key` under `fingerprint`.
fn has_strike(listed: &str, key: &str, fingerprint: &str) -> bool {
    let tag = format!("fp={fingerprint}");
    listed.lines().any(|line| {
        let mut parts = line.trim_start().strip_prefix("# strike ").into_iter().flat_map(str::split_whitespace);
        parts.next() == Some(key) && parts.next() == Some(tag.as_str())
    })
}

/// The keys `listed` holds a strike for under `fingerprint` ([`strike_line`]).
fn struck_keys(listed: &str, fingerprint: &str) -> FxHashSet<String> {
    listed
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("# strike ")?.split_whitespace().next())
        .filter(|key| has_strike(listed, key, fingerprint))
        .map(str::to_owned)
        .collect()
}

/// [`struck_keys`] of `warm-bad.txt` for this run.
fn strikes() -> FxHashSet<String> {
    let listed = super::blobs::dir().and_then(|d| std::fs::read_to_string(d.join(WARM_BAD_FILE)).ok());
    match listed {
        Some(listed) if !listed.is_empty() && !warm_bad_disabled() => struck_keys(&listed, &warm_fingerprint()),
        _ => FxHashSet::default(),
    }
}

fn bad_keys<R>(f: impl FnOnce(&mut FxHashSet<String>) -> R) -> R {
    let mut keys = BAD_KEYS.lock();
    let keys = keys.get_or_insert_with(|| {
        if warm_bad_disabled() {
            return Default::default();
        }
        let listed = super::blobs::dir()
            .and_then(|d| std::fs::read_to_string(d.join(WARM_BAD_FILE)).ok())
            .unwrap_or_default();
        if listed.is_empty() {
            return Default::default();
        }
        parse_bad_keys(&listed, &warm_fingerprint())
    });
    let res = f(keys);
    HAS_BAD_KEYS.store(!keys.is_empty(), Ordering::Release);
    BAD_KEYS_LOADED.store(true, Ordering::Release);
    res
}

fn is_bad_key(key: &str) -> bool {
    if BAD_KEYS_LOADED.load(Ordering::Acquire) && !HAS_BAD_KEYS.load(Ordering::Acquire) {
        return false;
    }
    bad_keys(|keys| keys.contains(key))
}

/// Whether the driver's compiler crashes are caught
/// (`REVIVE_COMPILER_GUARD=0`: not).
fn guard_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("REVIVE_COMPILER_GUARD").map_or(true, |v| v.trim() != "0"))
}

/// Worker threads that can be told apart by the guard, over the run.
const MAX_SLOTS: usize = 128;
/// Per worker slot: its compile crashed (set in the handler), where.
static CRASHED: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static FAULT_ADDR: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static FAULT_RIP: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
/// The event the handler signals (a Win32 handle).
static CRASH_EVENT: AtomicUsize = AtomicUsize::new(0);
/// What each slot's worker is making. Never locked by the handler.
static ACTIVE_JOBS: Mutex<Vec<Option<Arc<Pending>>>> = Mutex::new(Vec::new());

thread_local! {
    /// This worker's slot (`usize::MAX`: none).
    static WORKER_SLOT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    /// Whether this thread is inside the compile of a pipeline.
    static COMPILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What this worker is making (`None` on every other thread).
    static WORKER_JOB: std::cell::RefCell<Option<Arc<Pending>>> = const { std::cell::RefCell::new(None) };
}

/// The slot of the worker this thread is (`usize::MAX`: none).
pub(super) fn worker_slot() -> usize {
    WORKER_SLOT.get()
}

/// Whether something of the title may wait for the pipeline this thread
/// makes, so that its compile is not put off (`super::compile_room`): always
/// on a thread that is no worker; on a worker, once a draw or dispatch asked
/// for it or the title bound it. Where draws do not wait for as long as it
/// takes (no [`HEARTBEAT`], [`waits_for_all`]), also while any pipeline asked
/// for is queued: a dispatch that needs this worker for it could be lost.
pub(super) fn waited_for_now() -> bool {
    WORKER_JOB.with_borrow(|job| job.as_ref().is_none_or(|p| p.wanted()))
        || (HEARTBEAT.load(Ordering::Relaxed) == 0 && !QUEUE.lock().requested.is_empty())
}

/// A worker's compile of `p`: noted for the guard and for
/// [`waited_for_now`] while it lasts.
struct Compile {
    slot: usize,
}

impl Compile {
    fn begin(slot: usize, p: &Arc<Pending>) -> Compile {
        WORKER_JOB.set(Some(p.clone()));
        if slot < MAX_SLOTS && guard_on() && AMDXC_END.load(Ordering::Acquire) != 0 {
            let mut jobs = ACTIVE_JOBS.lock();
            if jobs.len() < MAX_SLOTS {
                jobs.resize(MAX_SLOTS, None);
            }
            jobs[slot] = Some(p.clone());
            COMPILING.set(true);
        }
        Compile { slot }
    }
}

impl Drop for Compile {
    fn drop(&mut self) {
        WORKER_JOB.set(None);
        if COMPILING.replace(false) && self.slot < MAX_SLOTS {
            let mut jobs = ACTIVE_JOBS.lock();
            if let Some(job) = jobs.get_mut(self.slot) {
                *job = None;
            }
        }
    }
}

/// Installs the handler for the driver's compiler crashing (AMD's does on an
/// RX 9070 XT, and not on the same pipelines in every run: an access of the
/// first pages in `amdxc64.dll`, issue #208) and the thread that deals with
/// what it left. The handler does the least there is: it notes where,
/// signals, and leaves the worker asleep for good. No allocation, no lock,
/// no file: the crash may have been under any of them. The watcher puts the
/// pipeline on the list of those left out (`warm-bad.txt`), says it is not
/// made and starts another worker.
fn guard_start() {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    use windows_sys::Win32::System::Threading::CreateEventW;
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !guard_on() {
        return;
    }
    ONCE.call_once(|| {
        // Only AMD's D3D12 compiler is known to crash so (#208): with no
        // `amdxc64.dll` in the process (other vendors, Wine/vkd3d) nothing
        // is caught, and where it is loaded only faults inside it are.
        let Some((base, end)) = amdxc_range() else {
            tracing::info!("the driver's compiler guard is not installed: amdxc64.dll is not loaded (not an AMD D3D12 driver)");
            return;
        };
        AMDXC_BASE.store(base, Ordering::Relaxed);
        AMDXC_END.store(end, Ordering::Release);
        // SAFETY: an unnamed auto-reset event, no security attributes.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            tracing::warn!("no event for the driver's compiler crashes: they are not caught");
            return;
        }
        CRASH_EVENT.store(event as usize, Ordering::Release);
        let spawned = std::thread::Builder::new().name("vx-pipeline-watch".into()).spawn(watch);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "no thread for the driver's compiler crashes: they are not caught");
            return;
        }
        // SAFETY: a handler that lives as long as the process.
        unsafe {
            AddVectoredExceptionHandler(1, Some(compiler_crashed));
        }
        tracing::info!("the driver's compiler crashing on a worker is caught (REVIVE_COMPILER_GUARD=0: not)");
    });
}

/// Where `amdxc64.dll` is mapped, `[base, end)`: set once by [`guard_start`]
/// before the handler is added, read by the handler without a lock.
static AMDXC_BASE: AtomicU64 = AtomicU64::new(0);
static AMDXC_END: AtomicU64 = AtomicU64::new(0);

/// The range `amdxc64.dll` is mapped at, if it is loaded.
fn amdxc_range() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::ProcessStatus::{K32GetModuleInformation, MODULEINFO};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let name: Vec<u16> = "amdxc64.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name; the module, if found, stays loaded with
    // the device, and the query only fills `info`.
    unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            return None;
        }
        let mut info: MODULEINFO = std::mem::zeroed();
        if K32GetModuleInformation(GetCurrentProcess(), module, &mut info, std::mem::size_of::<MODULEINFO>() as u32) == 0 {
            return None;
        }
        let base = info.lpBaseOfDll as u64;
        Some((base, base + u64::from(info.SizeOfImage)))
    }
}

/// The handler: a worker inside a compile read or wrote one of the first
/// pages, at an instruction of `amdxc64.dll`. See [`guard_start`].
unsafe extern "system" fn compiler_crashed(
    info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_CONTINUE_SEARCH;
    use windows_sys::Win32::System::Threading::{SetEvent, Sleep};
    // SAFETY: the system passes a live record.
    unsafe {
        let record = &*(*info).ExceptionRecord;
        if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || record.NumberParameters < 2
            || record.ExceptionInformation[1] >= 0x10000
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if !COMPILING.try_with(|c| c.get()).unwrap_or(false) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // Only a fault of AMD's compiler itself: any other code's access
        // violation is left to its own handlers (or to end the run).
        #[cfg(target_arch = "x86_64")]
        {
            let rip = (*(*info).ContextRecord).Rip;
            if rip < AMDXC_BASE.load(Ordering::Relaxed) || rip >= AMDXC_END.load(Ordering::Acquire) {
                return EXCEPTION_CONTINUE_SEARCH;
            }
        }
        let slot = WORKER_SLOT.try_with(|s| s.get()).unwrap_or(usize::MAX);
        if slot >= MAX_SLOTS {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let _ = COMPILING.try_with(|c| c.set(false));
        FAULT_ADDR[slot].store(record.ExceptionInformation[1] as u64, Ordering::Relaxed);
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the system passes a live context.
        FAULT_RIP[slot].store((*(*info).ContextRecord).Rip, Ordering::Relaxed);
        CRASHED[slot].store(true, Ordering::Release);
        let event = CRASH_EVENT.load(Ordering::Acquire);
        if event != 0 {
            // SAFETY: the event lives as long as the process.
            SetEvent(event as windows_sys::Win32::Foundation::HANDLE);
        }
        loop {
            // SAFETY: a plain sleep.
            Sleep(u32::MAX - 1);
        }
    }
}

/// How long pipelines may be in the making with none created by the driver
/// since its compiler crashed before the run is ended ([`watch`]). The
/// longest compiles seen took 14 s.
const STUCK_AFTER_CRASH: Duration = Duration::from_secs(120);

/// The thread that deals with the workers the compiler crashed under.
///
/// A crashed worker sleeps inside the driver, holding whatever the driver
/// held there: if that is a lock of its own, every later creation waits on
/// it for good and the title stands frozen. So after a crash, pipelines
/// in the making with none created or loaded by the driver for
/// [`STUCK_AFTER_CRASH`] end the run as a host failure: the pipeline is on
/// `warm-bad.txt` already, and the next run passes over it.
fn watch() {
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    let created = || super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed);
    // Since the last crash: when, and the driver's creations then.
    let mut since: Option<(Instant, u64)> = None;
    loop {
        let event = CRASH_EVENT.load(Ordering::Acquire);
        let wait = if since.is_some() { 5_000 } else { INFINITE };
        // SAFETY: the event lives as long as the process.
        unsafe { WaitForSingleObject(event as windows_sys::Win32::Foundation::HANDLE, wait) };
        for slot in 0..MAX_SLOTS {
            if CRASHED[slot].swap(false, Ordering::AcqRel) {
                lost(slot);
                since = Some((Instant::now(), created()));
            }
        }
        if let Some((at, then)) = since {
            // Disarmed only by the driver creating or loading a pipeline
            // again: `lost` already took the crashed worker out of the busy
            // count, so nothing in the making right after a crash says
            // nothing about the driver's state. While nothing is in the
            // making the clock restarts, so a later compile that never
            // returns (the crash left a driver lock held) still ends the run.
            if created() != then {
                since = None;
            } else if making_now() == 0 {
                since = Some((Instant::now(), then));
            } else if at.elapsed() >= STUCK_AFTER_CRASH {
                crate::host::fail(format_args!(
                    "pipelines: none created in {} s since the driver's compiler crashed, with {} in the making: \
                     the driver is stuck where the crash left it. The pipeline it crashed on is in warm-bad.txt, \
                     and the next run passes over it (issue #208; REVIVE_COMPILER_GUARD=0: not caught)",
                    STUCK_AFTER_CRASH.as_secs(),
                    making_now()
                ));
            }
        }
    }
}

/// The worker at `slot` is gone with the pipeline it was making.
fn lost(slot: usize) {
    let job = {
        let mut jobs = ACTIVE_JOBS.lock();
        jobs.get_mut(slot).and_then(Option::take)
    };
    let Some(p) = job else {
        return;
    };
    // Asleep in the driver for good: what it compiled is free for the others.
    QUEUE.lock().done(slot);
    super::compile_room::lost(slot);
    GUARD_CAUGHT.fetch_add(1, Ordering::Relaxed);
    tracing::error!(
        key = p.key,
        shaders = ?p.shaders,
        rip = format_args!("{:#x}", FAULT_RIP[slot].load(Ordering::Relaxed)),
        address = format_args!("{:#x}", FAULT_ADDR[slot].load(Ordering::Relaxed)),
        "the driver's compiler crashed making a pipeline: it is left out, the worker is replaced (issue #208; REVIVE_COMPILER_GUARD=0: not caught)"
    );
    // Left out for the rest of this run either way.
    let known = bad_keys(|keys| !keys.insert(p.key.clone()));
    if !known
        && let Some(dir) = super::blobs::dir()
    {
        use std::io::Write;
        let path = dir.join(WARM_BAD_FILE);
        let fingerprint = warm_fingerprint();
        // These crashes depend on load and do not hit the same pipelines
        // every run, and a lasting pipeline left out stays broken in every
        // later run: the first crash is only a strike (a comment, which no
        // reader of the file takes as an entry); a second crash of the same
        // pipeline under the same fingerprint, in a later run, lists it.
        let listed = std::fs::read_to_string(&path).unwrap_or_default();
        let line = if has_strike(&listed, &p.key, &fingerprint) {
            format_bad_entry(&p.key, &fingerprint, &format!("ended the compiler in two runs: {:?}", p.shaders))
        } else {
            strike_line(&p.key, &fingerprint, &format!("{:?}", p.shaders))
        };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{line}");
        }
    }
    let _ = p.made.set(None);
    std::sync::atomic::fence(Ordering::SeqCst);
    notify_done();
    // The crashed worker never comes back from its compile: drop its busy
    // and worker counts before replacing it, and count its queue slot done.
    BUSY.fetch_sub(1, Ordering::Relaxed);
    WORKERS.fetch_sub(1, Ordering::Relaxed);
    left_worker(&p);
    // Each crashed worker stays parked with what the driver allocated for
    // its compile (hundreds of MB), so replacements are bounded: past that
    // the run ends, saying so, rather than growing past the worker cap.
    let caught = GUARD_CAUGHT.load(Ordering::Relaxed);
    if caught > MAX_GUARD_REPLACEMENTS {
        crate::host::fail(format_args!(
            "pipelines: the driver's compiler crashed {caught} times in this run; each crash is noted in warm-bad.txt \
             and a pipeline that crashes it in two runs is left out from then on (issue #208; REVIVE_COMPILER_GUARD=0: \
             not caught)"
        ));
    } else if !spawn_worker() {
        tracing::warn!("no worker to take the place of the one the compiler crashed under");
    }
}

/// Workers [`lost`] replaces in one run before the run is ended.
const MAX_GUARD_REPLACEMENTS: u64 = 4;

/// `REVIVE_PRELOAD=1` (off unless set): the run only makes the pipelines the
/// list of earlier runs names, then leaves before any input, once the
/// list and the blobs are on disk; the next start finds them all and its
/// hold at the menu is short. `REVIVE_PRELOAD_FLUSH_S` (default 120): how long
/// it waits at most for the blob writer before leaving.
fn preload_done(made: u64) {
    super::blobs::save_created();
    // The blobs are written by their own thread: until it has none left.
    let limit = Duration::from_secs(flush_limit_s(std::env::var("REVIVE_PRELOAD_FLUSH_S").ok().as_deref()));
    let began = Instant::now();
    while !flushed(super::blobs::queued_writes(), began.elapsed(), limit) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let not_written = super::blobs::queued_writes();
    tracing::info!(made, blobs_not_written = not_written, "pipelines: preload done, leaving");
    vx_core::stdio::finish();
    std::process::exit(0);
}

const PRELOAD_FLUSH_S: u64 = 120;

/// Whether `REVIVE_PRELOAD`'s value asks for a preload run, which leaves
/// before any input: only `1` (or `on`, `true`, `yes`), case and
/// surrounding whitespace ignored. Anything else, empty and `0 ` (cmd
/// keeps the space in `set REVIVE_PRELOAD=0 && ...`) among them, is a
/// normal run.
fn preload_asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

pub(super) fn is_preload_run() -> bool {
    static PRELOAD: OnceLock<bool> = OnceLock::new();
    *PRELOAD.get_or_init(|| preload_asked(std::env::var("REVIVE_PRELOAD").ok().as_deref()))
}

/// `REVIVE_PRELOAD_FLUSH_S`'s value in seconds, [`PRELOAD_FLUSH_S`] when unset or not a number.
fn flush_limit_s(value: Option<&str>) -> u64 {
    value.and_then(|s| s.trim().parse().ok()).unwrap_or(PRELOAD_FLUSH_S)
}

/// Whether a preload run leaves: the blob writer has none queued (and had
/// a moment to be handed the last), or `limit` has passed. With a fixed
/// wait of 10 s a run of 12 workers left 5,722 of 74,632 blobs unwritten.
fn flushed(queued: u64, waited: Duration, limit: Duration) -> bool {
    waited >= limit || (queued == 0 && waited >= Duration::from_secs(1).min(limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_world_load_marks_at_most_its_cap_and_none_when_commit_is_low() {
        for cap in [256, 512, 1024] {
            let last = u64::try_from(cap).unwrap() - 1;
            assert!(world_load_may_mark(0, cap, false), "cap {cap}");
            assert!(world_load_may_mark(last, cap, false), "cap {cap}: the last one");
            assert!(!world_load_may_mark(last + 1, cap, false), "cap {cap}: past it");
            assert!(!world_load_may_mark(0, cap, true), "cap {cap}: commit low");
        }
        assert!(!world_load_may_mark(256, 256, false));
        assert!(world_load_may_mark(256, 512, false));
    }

    #[test]
    fn world_load_places_taken_at_once_never_pass_the_cap() {
        const THREADS: usize = 8;
        for cap in [1usize, 3, 7] {
            for _ in 0..100 {
                let marked = AtomicU64::new(0);
                let start = std::sync::Barrier::new(THREADS);
                let got: usize = std::thread::scope(|s| {
                    let asking: Vec<_> = (0..THREADS)
                        .map(|_| {
                            s.spawn(|| {
                                start.wait();
                                usize::from(take_world_load_place(&marked, cap))
                            })
                        })
                        .collect();
                    asking.into_iter().map(|t| t.join().expect("world load thread")).sum()
                });
                assert_eq!(got, cap, "cap {cap}: places given");
                assert_eq!(marked.load(Ordering::Relaxed), cap as u64, "cap {cap}: the count");
            }
        }
        let marked = AtomicU64::new(0);
        assert!(take_world_load_place(&marked, 2));
        assert!(take_world_load_place(&marked, 2));
        assert!(!take_world_load_place(&marked, 2));
        assert_eq!(marked.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn world_load_cap_scales_with_commit_headroom() {
        const GIB: u64 = 1 << 30;
        assert_eq!(world_load_cap(None), 256);
        assert_eq!(world_load_cap(Some(0)), 256);
        assert_eq!(world_load_cap(Some(8 * GIB - 1)), 256);
        assert_eq!(world_load_cap(Some(8 * GIB)), 512);
        assert_eq!(world_load_cap(Some(16 * GIB - 1)), 512);
        assert_eq!(world_load_cap(Some(16 * GIB)), 1024);
        assert_eq!(world_load_cap(Some(u64::MAX)), 1024);
    }

    #[test]
    fn a_warmed_pipeline_is_queued_again_only_for_the_world_load() {
        assert!(!queue_skips_warmed(false, false));
        assert!(!queue_skips_warmed(false, true));
        assert!(queue_skips_warmed(true, false));
        assert!(!queue_skips_warmed(true, true));
    }

    #[test]
    fn world_load_window_needs_the_detour_and_closes() {
        let ended = 10_000;
        // Open: detour placed, hold over, phases not built, within the window.
        assert!(in_world_load(true, false, false, ended, ended + 5_000));
        // No detour (no hook for this build, or not placed): never opens.
        assert!(!in_world_load(false, false, false, ended, ended + 5_000));
        // Still at the menu's hold, or the hold never ended.
        assert!(!in_world_load(true, true, false, ended, ended + 5_000));
        assert!(!in_world_load(true, false, false, 0, 5_000));
        // The render phases are built: closed.
        assert!(!in_world_load(true, false, true, ended, ended + 5_000));
        // Past the time limit: closed.
        assert!(in_world_load(true, false, false, ended, ended + WORLD_LOAD_WINDOW_MS - 1));
        assert!(!in_world_load(true, false, false, ended, ended + WORLD_LOAD_WINDOW_MS));
    }

    #[test]
    fn keep_world_load_is_on_unless_disabled() {
        assert!(parse_keep_world_load(None));
        assert!(parse_keep_world_load(Some("")));
        assert!(parse_keep_world_load(Some("1")));
        assert!(parse_keep_world_load(Some(" 1 ")));
        assert!(parse_keep_world_load(Some("on")));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!parse_keep_world_load(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn a_full_world_load_stops_reading_the_commit() {
        assert!(world_load_reads_commit(0, 1024));
        assert!(world_load_reads_commit(DRAWN_COMMIT_CHECK_STRIDE, 1024));
        assert!(!world_load_reads_commit(DRAWN_COMMIT_CHECK_STRIDE + 1, 1024));
        assert!(!world_load_reads_commit(1024, 1024));
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_system_commit_sample() {
        use std::hint::black_box;
        use std::time::Instant;
        use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};

        const OLD_ITERS: u32 = 200;
        const NEW_ITERS: u32 = 50_000;

        let t0 = Instant::now();
        let mut sink = 0u64;
        for _ in 0..OLD_ITERS {
            let size = size_of::<PERFORMANCE_INFORMATION>() as u32;
            let mut info = PERFORMANCE_INFORMATION { cb: size, ..Default::default() };
            // SAFETY: writable PERFORMANCE_INFORMATION buffer.
            if unsafe { K32GetPerformanceInfo(&mut info, size) } != 0 {
                sink ^= (info.CommitTotal as u64).wrapping_mul(info.PageSize as u64);
            }
        }
        let old_us = t0.elapsed().as_secs_f64() * 1e6 / f64::from(OLD_ITERS);
        black_box(sink);

        let t1 = Instant::now();
        let mut sink2 = 0u64;
        for _ in 0..NEW_ITERS {
            if let Some(c) = SystemCommit::sample() {
                sink2 ^= c.headroom();
            }
        }
        let new_us = t1.elapsed().as_secs_f64() * 1e6 / f64::from(NEW_ITERS);
        black_box(sink2);
        eprintln!(
            "SystemCommit::sample(): K32GetPerformanceInfo={old_us:.2} us/call vs GlobalMemoryStatusEx={new_us:.3} us/call ({:.1}x faster)",
            old_us / new_us
        );
    }

    /// Every listed and created pipeline is held for unless the switch says
    /// `0` (or its alias `REVIVE_LAZY_PIPELINES` says `1`); a preload run
    /// always is.
    #[test]
    fn every_pipeline_is_held_for_unless_turned_off() {
        // Unset, empty or unknown: on.
        assert!(hold_all_asked(None, None, None));
        assert!(hold_all_asked(None, Some(""), None));
        assert!(hold_all_asked(None, Some("maybe"), None));
        for on in ["1", "on", "TRUE", " yes "] {
            assert!(hold_all_asked(None, Some(on), None), "{on:?}");
        }
        // The opt-out, cmd's trailing space included.
        for off in ["0", "0 ", " off", "False", "NO"] {
            assert!(!hold_all_asked(None, Some(off), None), "{off:?}");
        }
        // VODKA's name for the opt-out.
        for lazy in ["1", "on", " true ", "yes"] {
            assert!(!hold_all_asked(None, None, Some(lazy)), "{lazy:?}");
        }
        for not_lazy in ["0", "", "off", "no"] {
            assert!(hold_all_asked(None, None, Some(not_lazy)), "{not_lazy:?}");
        }
        // An explicit value of the switch itself wins over the alias.
        assert!(hold_all_asked(None, Some("1"), Some("1")));
        assert!(!hold_all_asked(None, Some("0"), Some("0")));
        // A preload run holds for all, whatever the others say.
        assert!(hold_all_asked(Some("1"), Some("0"), Some("1")));
        assert!(!hold_all_asked(Some("0 "), Some("0"), None));
    }

    #[test]
    fn asking_ahead_is_on_unless_turned_off() {
        assert!(parse_ask_ahead(None));
        for on in ["1", "", "on", "yes", "anything"] {
            assert!(parse_ask_ahead(Some(on)), "{on:?}");
        }
        for off in ["0", "0 ", "off", "FALSE", " no"] {
            assert!(!parse_ask_ahead(Some(off)), "{off:?}");
        }
    }

    /// One bound ahead of its draw ([`ask_ahead`]) is kept as one a draw
    /// asked for: not made only for its blob, not released once made.
    #[test]
    fn a_pipeline_asked_ahead_is_neither_made_for_its_blob_nor_released() {
        let p = pending("pixel", "bound ahead");
        assert!(p.needs_blob_only(false));
        p.ahead.store(true, Ordering::Relaxed);
        assert!(!p.needs_blob_only(false));
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!p.release_if_unasked(false));
        assert!(!p.warmed.load(Ordering::Relaxed));
        assert_eq!(p.queue_state.load(Ordering::Relaxed), MAKING);
        // Passed over by the manifest before the bind: made after all.
        let made = warm_or_make(true, || panic!("undescribed"), || p.release_if_unasked(false), || Some("host pipeline"));
        assert_eq!(made, Some(Some("host pipeline")));
        // Nor fast-skipped at the start.
        p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        assert_eq!(p.skip_if_unqueued(), ListedSkip::Ineligible);
        // Without the mark: released as before.
        let q = pending("pixel", "not bound");
        q.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(q.release_if_unasked(false));
        assert!(q.warmed.load(Ordering::Relaxed));
        assert_eq!(q.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        // The bind is no draw.
        assert_eq!(p.asked.load(Ordering::Relaxed), u64::MAX);
    }

    /// [`ask_ahead`] leaves made, quad mask and requested pipelines alone.
    #[test]
    fn asking_ahead_leaves_made_quad_and_asked_pipelines_alone() {
        let made = pending("pixel", "made");
        let _ = made.made.set(None);
        ask_ahead_enabled(&made, |_| panic!("already made"));
        assert!(!made.ahead.load(Ordering::Relaxed));
        assert_eq!(made.queue_state.load(Ordering::Relaxed), NOT_QUEUED);

        let base = pending("pixel", "base");
        let quad = Arc::new(Pending::quad_of(&base));
        ask_ahead_enabled(&quad, |_| panic!("quad variant"));
        assert!(!quad.ahead.load(Ordering::Relaxed));
        assert_eq!(quad.queue_state.load(Ordering::Relaxed), NOT_QUEUED);

        let asked = pending("pixel", "asked");
        asked.queue_state.store(REQUESTED, Ordering::Relaxed);
        ask_ahead_enabled(&asked, |_| panic!("already requested"));
        assert!(!asked.ahead.load(Ordering::Relaxed));
        assert_eq!(asked.queue_state.load(Ordering::Relaxed), REQUESTED);
    }

    #[test]
    fn bind_raises_an_active_worker_once_until_completion() {
        let locks = [const { Mutex::new(()) }; 3];
        let marks = [const { AtomicU8::new(BOOST_NONE) }; 3];
        for in_play in [false, true] {
            let mut queue = Queue::new();
            let p = pending("pixel", "running before bind");
            let taken = if in_play {
                queue.play_cap = 1;
                queue.play.push_back(p.clone());
                queue.pop_play(2, false)
            } else {
                assert_eq!(queue.push(&p, QUEUED), Some(true));
                queue.pop(2)
            };
            assert!(Arc::ptr_eq(&taken.unwrap(), &p));
            let (lock, mark) = (&locks[2], &marks[2]);
            assert!(!boost_on_pop(lock, mark, &p, || panic!("still background work")));
            ask_ahead_enabled(&p, |job| {
                assert!(boost_maker_in(job, &locks, &marks, |i| i == 2));
            });
            assert_eq!(mark.load(Ordering::SeqCst), BOOST_RAISED);
            assert!(p.ahead.load(Ordering::Relaxed));
            assert_eq!(p.queue_state.load(Ordering::Relaxed), MAKING);
            assert_eq!(p.asked.load(Ordering::Relaxed), u64::MAX);
            ask_ahead_enabled(&p, |_| panic!("duplicate bind"));
            if in_play {
                lower_for_play(lock, mark, || panic!("lowered after bind"));
            }
            assert!(!boost_maker_in(&p, &locks, &marks, |_| panic!("raised again at draw")));
            drop(Making::new(&p.maker, worker_id(2)));
            assert_eq!(after_made(lock, mark, Some(false)), None);
            assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
        }
    }

    #[test]
    fn bind_and_pop_share_one_raise_in_either_order() {
        for worker_first in [false, true] {
            let mut queue = Queue::new();
            let p = pending("pixel", "bind just after pop");
            assert_eq!(queue.push(&p, QUEUED), Some(true));
            let job = queue.pop(0).unwrap();
            let (lock, mark) = priority_slot();
            let at_pop = || boost_on_pop(&lock, &mark, &job, || true);
            ask_ahead_enabled(&p, |bound| {
                if worker_first {
                    assert!(at_pop());
                }
                let raised = boost_maker_in(
                    bound,
                    std::slice::from_ref(&lock),
                    std::slice::from_ref(&mark),
                    |_| true,
                );
                assert_eq!(raised, !worker_first);
            });
            assert_eq!(mark.load(Ordering::SeqCst), BOOST_RAISED);
            if !worker_first {
                assert!(!at_pop());
            }
        }
    }

    #[test]
    fn bind_never_raises_an_absent_or_finished_worker() {
        let locks = [Mutex::new(())];
        let marks = [AtomicU8::new(BOOST_NONE)];
        for maker in [0, worker_id(0), worker_id(1)] {
            let p = pending("pixel", "no live worker");
            p.queue_state.store(MAKING, Ordering::Relaxed);
            p.maker.store(maker, Ordering::Release);
            ask_ahead_enabled(&p, |job| {
                if maker == worker_id(0) {
                    // The worker finished between the queue and priority locks.
                    let _ = job.made.set(None);
                }
                assert!(!boost_maker_in(job, &locks, &marks, |_| panic!("no worker to raise")));
            });
            assert!(p.ahead.load(Ordering::Relaxed));
            assert_eq!(marks[0].load(Ordering::SeqCst), BOOST_NONE);
        }
    }

    /// Where the title's watchdog heartbeat is not known (tests never feed
    /// it), a bind asks for nothing: a draw then waits only within its
    /// frame's budget for one a worker took, and would lose a draw it made
    /// whole on its own thread before.
    #[test]
    fn asking_ahead_does_nothing_without_the_watchdog_heartbeat() {
        assert_eq!(HEARTBEAT.load(Ordering::Relaxed), 0);
        let making = pending("pixel", "making, no heartbeat");
        making.queue_state.store(MAKING, Ordering::Relaxed);
        ask_ahead(&making);
        assert!(!making.ahead.load(Ordering::Relaxed));
        let unqueued = pending("pixel", "not queued, no heartbeat");
        ask_ahead(&unqueued);
        assert!(!unqueued.ahead.load(Ordering::Relaxed));
        assert_eq!(unqueued.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
    }

    #[test]
    fn asking_ahead_queues_only_what_is_not_asked_for_or_being_made() {
        assert!(ahead_starts(NOT_QUEUED));
        assert!(ahead_starts(QUEUED));
        assert!(!ahead_starts(REQUESTED));
        assert!(!ahead_starts(MAKING));
    }

    #[test]
    fn commit_headroom_saturates_at_zero() {
        let commit = SystemCommit { used: 60 << 30, limit: 64 << 30 };
        assert_eq!(commit.headroom(), 4 << 30);
        let over_limit = SystemCommit { used: 65 << 30, ..commit };
        assert_eq!(over_limit.headroom(), 0);
    }

    #[test]
    fn skip_if_unqueued_refuses_queued_and_making_pipelines() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        // Queued by a concurrent `created()`: must NOT clobber queue_state or set warmed.
        p.queue_state.store(QUEUED, Ordering::Relaxed);
        assert_eq!(p.skip_if_unqueued(), ListedSkip::Ineligible);
        assert_eq!(p.queue_state.load(Ordering::Relaxed), QUEUED);
        assert!(!p.warmed.load(Ordering::Relaxed));

        // Being compiled by a worker: must NOT reset queue_state.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(p.skip_if_unqueued(), ListedSkip::Ineligible);
        assert_eq!(p.queue_state.load(Ordering::Relaxed), MAKING);
        assert!(!p.warmed.load(Ordering::Relaxed));

        // Already asked for: must NOT skip even if NOT_QUEUED.
        p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        p.asked.store(0, Ordering::Relaxed);
        assert_eq!(p.skip_if_unqueued(), ListedSkip::Ineligible);
        assert!(!p.warmed.load(Ordering::Relaxed));

        // Unasked AND NOT_QUEUED: fast-skip succeeds cleanly.
        p.asked.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(p.skip_if_unqueued(), ListedSkip::First);
        assert_eq!(p.skip_if_unqueued(), ListedSkip::AlreadyWarmed);
        assert!(p.warmed.load(Ordering::Relaxed));
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
    }

    #[test]
    fn catalogue_and_worker_races_account_for_one_warmup_and_still_admit_draws() {
        for priority in [QUEUED, REQUESTED] {
            let p = Arc::new(Pending::new(Vec::new(), None));
            let mut queue = Queue::new();
            p.queue_state.store(MAKING, Ordering::Relaxed);
            assert!(p.release_if_unasked(false));
            assert_eq!(p.skip_if_unqueued(), ListedSkip::AlreadyWarmed);
            assert_eq!(queue.push(&p, QUEUED), None);
            if priority == QUEUED {
                p.world.store(true, Ordering::Relaxed);
                assert_eq!(p.skip_if_unqueued(), ListedSkip::Ineligible);
            }
            assert_eq!(queue.push(&p, priority), Some(true));
        }
    }

    #[test]
    fn only_disk_warmed_unasked_pipelines_become_eligible_for_recreation() {
        let base = Arc::new(Pending::new(Vec::new(), None));
        let quad = Pending::quad_of(&base);
        for pipeline in [&*base, &quad] {
            pipeline.queue_state.store(MAKING, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(true));
            assert!(!pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(0, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(false));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(u64::MAX, Ordering::Relaxed);
            assert!(pipeline.release_if_unasked(false));
            assert!(pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        }
    }

    #[test]
    fn preload_runs_only_when_asked_for() {
        assert!(!preload_asked(None));
        // `set REVIVE_PRELOAD=0 && revive-runtime ...` in cmd keeps the space before `&&`.
        for off in ["0", "0 ", " 0", "", " ", "off", "OFF", "false", "no"] {
            assert!(!preload_asked(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "True", "yes"] {
            assert!(preload_asked(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn flush_limit_reads_a_padded_number() {
        assert_eq!(flush_limit_s(None), PRELOAD_FLUSH_S);
        assert_eq!(flush_limit_s(Some("30")), 30);
        assert_eq!(flush_limit_s(Some("30 ")), 30);
        assert_eq!(flush_limit_s(Some("soon")), PRELOAD_FLUSH_S);
    }

    #[test]
    fn the_longest_wait_is_off_by_default_and_from_20_to_600_s() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("no"), Some("-5"), Some("soon")] {
            assert_eq!(parse_wait_most(off), None, "{off:?}");
        }
        let s = |v: &str| parse_wait_most(Some(v)).map(|d| d.as_secs());
        assert_eq!([s("1"), s(" ON "), s("yes")], [Some(60); 3]);
        assert_eq!([s("5"), s("45"), s("9999")], [Some(20), Some(45), Some(600)]);
    }

    #[test]
    fn only_a_draw_whose_loss_does_not_last_is_given_up() {
        let (short, most) = (Duration::from_secs(59), Duration::from_secs(60));
        assert!(gives_up(false, most, Some(most)));
        assert!(!gives_up(false, short, Some(most)));
        assert!(!gives_up(false, Duration::MAX, None), "off: however long");
        assert!(!gives_up(true, Duration::MAX, Some(most)), "compute, culling, baking: never");
    }

    #[test]
    fn one_given_up_is_not_waited_for_again() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        p.given_up.store(true, Ordering::Relaxed);
        // Nobody makes it: without the mark this wait would not end.
        wait_for(&p, 0);
        assert!(p.made.get().is_none());
    }

    #[test]
    fn a_workers_compile_is_waited_for_once_its_pipeline_is_asked_for() {
        assert!(waited_for_now(), "a thread that is no worker");
        let p = Arc::new(Pending::new(Vec::new(), None));
        let compile = Compile::begin(usize::MAX, &p);
        assert!(WORKER_JOB.with_borrow(|job| job.as_ref().is_some_and(|job| !job.wanted())));
        p.asked.store(7, Ordering::Relaxed);
        assert!(waited_for_now());
        p.asked.store(u64::MAX, Ordering::Relaxed);
        p.ahead.store(true, Ordering::Relaxed);
        assert!(waited_for_now(), "bound ahead of its draw");
        drop(compile);
        assert!(WORKER_JOB.with_borrow(Option::is_none));
    }

    #[test]
    fn parse_wait_budget_handles_opt_in_values() {
        assert_eq!(parse_wait_budget(None), None);
        assert_eq!(parse_wait_budget(Some("")), None);
        assert_eq!(parse_wait_budget(Some("0")), None);
        assert_eq!(parse_wait_budget(Some(" 0 ")), None);
        assert_eq!(parse_wait_budget(Some("-5")), None);
        assert_eq!(parse_wait_budget(Some("invalid")), None);
        assert_eq!(parse_wait_budget(Some("8")), Some(Duration::from_millis(8)));
        assert_eq!(parse_wait_budget(Some(" 12 ")), Some(Duration::from_millis(12)));
    }

    #[test]
    fn parse_quad_prewarm_is_on_only_for_one() {
        assert!(!parse_quad_prewarm(None));
        assert!(!parse_quad_prewarm(Some("")));
        assert!(!parse_quad_prewarm(Some("0")));
        assert!(!parse_quad_prewarm(Some("true")));
        assert!(!parse_quad_prewarm(Some("11")));
        assert!(parse_quad_prewarm(Some("1")));
        assert!(parse_quad_prewarm(Some(" 1 ")));
    }

    #[test]
    fn default_workers_are_capped_by_memory_and_never_exceed_the_processors_share() {
        // One steady worker per physical core (logical / 2), capped at 8 and RAM ((ram - 6) / 2).
        assert_eq!(default_workers_for(12, Some(31)), 6);
        assert_eq!(default_workers_for(12, Some(32)), 6);
        assert_eq!(default_workers_for(24, Some(31)), 8);
        assert_eq!(default_workers_for(12, Some(15)), 4);
        assert_eq!(default_workers_for(12, Some(23)), 6);
        assert_eq!(default_workers_for(12, Some(63)), 6);
        assert_eq!(default_workers_for(12, None), 6);
        assert_eq!(default_workers_for(32, Some(63)), 8);
        assert_eq!(default_workers_for(32, Some(127)), 8);
        assert_eq!(default_workers_for(64, Some(255)), 8);
        // Never fewer than 2, and memory never raises the count past CPU target.
        assert_eq!(default_workers_for(1, Some(7)), 2);
        assert_eq!(default_workers_for(4, Some(127)), 2);
    }

    fn pending(stage: &'static str, name: &str) -> Arc<Pending> {
        let shader = Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            full_hash: [0; 32],
            cull: false,
            container: Default::default(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            lists: OnceLock::new(),
            overwrite: OnceLock::new(),
        });
        Arc::new(Pending::new(vec![shader], None))
    }

    fn drained(queue: &mut Queue) -> Vec<String> {
        std::iter::from_fn(|| queue.pop(0)).map(|p| p.shaders[0].hash.clone()).collect()
    }

    #[test]
    fn queue_makes_asked_first_then_compute_then_graphics_then_background() {
        let mut queue = Queue::new();
        let [bg, v1, c1, v2, c2] = [
            pending("vertex", "bg"),
            pending("vertex", "v1"),
            pending("compute", "c1"),
            pending("vertex", "v2"),
            pending("compute", "c2"),
        ];
        assert_eq!(queue.push_in_lane(&bg, QUEUED, true), Some(true));
        for p in [&v1, &c1, &v2, &c2] {
            assert_eq!(queue.push(p, QUEUED), Some(true));
        }
        // Queued again changes nothing; asked for, it goes ahead of all.
        assert_eq!(queue.push(&v1, QUEUED), None);
        assert_eq!(queue.push(&v2, REQUESTED), Some(false));
        assert_eq!(drained(&mut queue), ["v2", "c1", "c2", "v1", "bg"]);
        assert_eq!(v1.queue_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn queue_passes_over_one_a_title_thread_claimed() {
        let mut queue = Queue::new();
        let [a, b] = [pending("compute", "a"), pending("compute", "b")];
        queue.push(&a, QUEUED);
        queue.push(&b, QUEUED);
        a.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(drained(&mut queue), ["b"]);
    }

    #[test]
    fn hold_priority_switch_parses_and_defaults_below() {
        assert!(parse_raise_in_hold(Some("normal")));
        assert!(parse_raise_in_hold(Some(" 1 ")));
        assert!(!parse_raise_in_hold(Some("other")));
        assert!(!parse_raise_in_hold(Some("Below")));
        assert!(!parse_raise_in_hold(None));
    }

    #[test]
    fn wait_boost_switch_parses_and_defaults_to_normal() {
        use windows_sys::Win32::System::Threading::{
            THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
        };
        assert_eq!(parse_wait_boost(None), THREAD_PRIORITY_NORMAL);
        assert_eq!(parse_wait_boost(Some("")), THREAD_PRIORITY_NORMAL);
        assert_eq!(parse_wait_boost(Some("normal")), THREAD_PRIORITY_NORMAL);
        assert_eq!(parse_wait_boost(Some("time_critical")), THREAD_PRIORITY_NORMAL);
        assert_eq!(parse_wait_boost(Some(" Above ")), THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(parse_wait_boost(Some("1")), THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(parse_wait_boost(Some("HIGHEST")), THREAD_PRIORITY_HIGHEST);
        assert_eq!(parse_wait_boost(Some("2")), THREAD_PRIORITY_HIGHEST);
    }

    #[test]
    fn low_thread_priority_adapts_to_process_priority_class() {
        use windows_sys::Win32::System::Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, REALTIME_PRIORITY_CLASS,
            THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_IDLE, THREAD_PRIORITY_LOWEST,
        };
        assert_eq!(low_thread_priority_for_class(NORMAL_PRIORITY_CLASS), THREAD_PRIORITY_BELOW_NORMAL);
        assert_eq!(low_thread_priority_for_class(0), THREAD_PRIORITY_BELOW_NORMAL);
        assert_eq!(low_thread_priority_for_class(ABOVE_NORMAL_PRIORITY_CLASS), THREAD_PRIORITY_LOWEST);
        assert_eq!(low_thread_priority_for_class(HIGH_PRIORITY_CLASS), THREAD_PRIORITY_IDLE);
        assert_eq!(low_thread_priority_for_class(REALTIME_PRIORITY_CLASS), THREAD_PRIORITY_IDLE);
    }

    #[test]
    fn warm_background_switch_is_opt_in() {
        assert_eq!(parse_warm_background(None), WarmBackground::Lazy);
        for off in ["", " ", "0", "off", "false", "no", "invalid", "automatic"] {
            assert_eq!(parse_warm_background(Some(off)), WarmBackground::Lazy, "{off:?}");
        }
        for on in ["1", " 1 ", "on", "TRUE", "yes"] {
            assert_eq!(parse_warm_background(Some(on)), WarmBackground::Eager, "{on:?}");
        }
        for auto in ["auto", " Auto "] {
            assert_eq!(parse_warm_background(Some(auto)), WarmBackground::InPlay, "{auto:?}");
        }
    }

    fn graphics_pending(shaders: &[&Arc<Shader>], targets: u32) -> Arc<Pending> {
        // Its default state names no depth format: what draws to a target has no depth test.
        let mut state = GraphicsState::default();
        state.targets.NumRenderTargets = targets;
        Arc::new(Pending::new(shaders.iter().map(|s| Arc::clone(s)).collect(), Some(Arc::new(state))))
    }

    fn program(stage: &'static str, name: &str) -> Arc<Shader> {
        pending(stage, name).shaders[0].clone()
    }

    #[test]
    fn with_dedup_a_worker_passes_over_the_new_shaders_another_compiles() {
        let [vs, ps, other_vs] = [program("vertex", "vs"), program("pixel", "ps"), program("vertex", "other")];
        let base = graphics_pending(&[&vs, &ps], 1);
        let shared = graphics_pending(&[&vs, &ps], 1);
        let other = graphics_pending(&[&other_vs], 1);
        let mut queue = Queue::new();
        queue.lookahead = Some(256);
        for p in [&base, &shared, &other] {
            queue.push(p, QUEUED);
        }
        queue.push(&base, REQUESTED);
        assert!(Arc::ptr_eq(&queue.pop(0).unwrap(), &base));
        assert_eq!(queue.compiling.len(), 2, "both shaders are new");
        assert!(Arc::ptr_eq(&queue.pop(1).unwrap(), &other), "the one sharing worker 0's shaders waits");
        queue.done(1);
        assert!(Arc::ptr_eq(&queue.pop(0).unwrap(), &shared));
        assert!(queue.compiling.is_empty(), "begun before: compiled by none now");

        // A quad mask variant's pixel stage is a program of its own.
        let quad = Arc::new(Pending::quad_of(&base));
        queue.push(&quad, QUEUED);
        assert!(Arc::ptr_eq(&queue.pop(1).unwrap(), &quad));
        assert_eq!(queue.compiling, [(1, shader_id(&ps) | 1)]);
        let again = Arc::new(Pending::quad_of(&base));
        queue.push(&again, REQUESTED);
        assert!(Arc::ptr_eq(&queue.pop(1).unwrap(), &again), "one asked for never waits for another");
        assert!(queue.compiling.is_empty());
    }

    #[test]
    fn without_dedup_or_past_the_lookahead_the_first_queued_goes() {
        let [vs, ps, other_vs] = [program("vertex", "vs"), program("pixel", "ps"), program("vertex", "other")];
        for (lookahead, second) in [(0, "shared"), (1, "shared"), (2, "other")] {
            let base = graphics_pending(&[&vs, &ps], 1);
            let shared = graphics_pending(&[&vs, &ps], 1);
            let other = graphics_pending(&[&other_vs], 1);
            let mut queue = Queue::new();
            queue.lookahead = Some(lookahead);
            for p in [&base, &shared, &other] {
                queue.push(p, QUEUED);
            }
            assert!(Arc::ptr_eq(&queue.pop(0).unwrap(), &base));
            let taken = queue.pop(1).unwrap();
            let wanted = if second == "shared" { &shared } else { &other };
            assert!(Arc::ptr_eq(&taken, wanted), "lookahead {lookahead}");
            if lookahead == 0 {
                assert!(queue.compiling.is_empty(), "nothing is kept without the switch");
            }
        }
        // A worker that leaves gives its shaders back.
        let mut queue = Queue::new();
        queue.compiling.extend([(2, 10), (3, 11)]);
        queue.done(3);
        assert_eq!(queue.compiling, [(2, 10)]);
    }

    #[test]
    fn the_dedup_switch_is_off_unless_asked_and_bounds_its_lookahead() {
        assert_eq!(parse_compile_lookahead(None, Some("64")), 0);
        assert_eq!(parse_compile_lookahead(Some("0"), None), 0);
        assert_eq!(parse_compile_lookahead(Some("1"), None), 256);
        assert_eq!(parse_compile_lookahead(Some(" on "), Some("64")), 64);
        assert_eq!(parse_compile_lookahead(Some("yes"), Some("0")), 256);
        assert_eq!(parse_compile_lookahead(Some("true"), Some("100000")), 4096);
        assert_eq!(parse_compile_lookahead(Some("1"), Some("many")), 256);
    }

    #[test]
    fn the_lane_made_in_play_takes_those_near_drawn_ones_then_effects_then_the_rest() {
        let [vs, drawn_vs] = [program("vertex", "vs"), program("vertex", "drawn vs")];
        let [ps, drawn_ps] = [program("pixel", "ps"), program("pixel", "drawn ps")];
        let drawn: FxHashSet<usize> = [&drawn_vs, &drawn_ps].into_iter().map(shader_id).collect();
        let rest = graphics_pending(&[&vs, &ps], 0);
        let effect = graphics_pending(&[&vs, &ps], 1);
        let some_drawn = graphics_pending(&[&drawn_vs, &ps], 0);
        let some_drawn_effect = graphics_pending(&[&drawn_vs, &ps], 1);
        let all_drawn = graphics_pending(&[&drawn_vs, &drawn_ps], 0);
        let mut jobs = vec![rest, effect, some_drawn, some_drawn_effect, all_drawn];
        let wanted: Vec<Arc<Pending>> = [4, 3, 2, 1, 0].iter().map(|&i: &usize| jobs[i].clone()).collect();
        play_order(&mut jobs, &drawn);
        assert!(jobs.iter().zip(&wanted).all(|(a, b)| Arc::ptr_eq(a, b)));
        // Of one rank, those of one pixel program stay side by side.
        let others = [program("pixel", "a"), program("pixel", "b")];
        let mut jobs: Vec<Arc<Pending>> =
            (0..6).map(|i| graphics_pending(&[&program("vertex", &i.to_string()), &others[i % 2]], 1)).collect();
        play_order(&mut jobs, &drawn);
        let changes = jobs.windows(2).filter(|w| !Arc::ptr_eq(&w[0].shaders[1], &w[1].shaders[1])).count();
        assert_eq!(changes, 1);
    }

    #[test]
    fn the_lane_made_in_play_has_a_sixth_of_the_processors_and_leaves_a_worker_free() {
        for (logical, workers) in [(1, 1), (4, 1), (6, 1), (11, 1), (12, 2), (16, 2), (18, 3), (24, 3), (64, 3)] {
            assert_eq!(play_workers_for(logical, 8), workers, "{logical} logical processors");
        }
        assert_eq!(play_workers_for(24, 3), 2);
        assert_eq!(play_workers_for(24, 2), 1);
        // The only worker there is, or the count not known yet.
        assert_eq!(play_workers_for(24, 1), 1);
        assert_eq!(play_workers_for(24, 0), 1);
    }

    #[test]
    fn the_lane_made_in_play_stands_back_and_hands_out_no_more_than_its_cap() {
        let mut queue = Queue::new();
        let jobs: Vec<Arc<Pending>> = ["a", "b", "c", "d"].iter().map(|name| pending("vertex", name)).collect();
        queue.play.extend(jobs.iter().cloned());
        assert!(queue.pop(0).is_none(), "none of the lane is among the queued ones");
        assert!(queue.pop_play(0, false).is_none(), "closed");
        queue.play_cap = 2;
        assert!(queue.pop_play(0, true).is_none(), "another is wanted");
        // Asked for, or passed over, since it was handed to the lane.
        assert_eq!(queue.push(&jobs[0], REQUESTED), Some(true));
        jobs[1].warmed.store(true, Ordering::Relaxed);
        let taken = queue.pop_play(3, false).unwrap();
        assert!(Arc::ptr_eq(&taken, &jobs[2]));
        assert_eq!(taken.maker.load(Ordering::Acquire), worker_id(3), "a draw that asks for it raises its worker");
        assert_eq!(queue.push(&taken, REQUESTED), None, "in the making: not queued a second time");
        assert!(Arc::ptr_eq(&queue.pop(1).unwrap(), &jobs[0]), "the one asked for goes by the queue");
        assert!(queue.pop_play(1, false).is_some());
        assert_eq!(queue.play_making, 2);
        queue.play.push_back(pending("vertex", "e"));
        assert!(queue.pop_play(2, false).is_none(), "the cap");
    }

    #[test]
    fn only_world_geometry_in_play_is_left_out_while_made() {
        assert!(geometry_left_out(false, false, false, true));
        assert!(!geometry_left_out(true, false, false, true), "at the menu's hold every draw waits");
        assert!(!geometry_left_out(false, true, false, true), "a quad mask variant has its base pipeline");
        assert!(!geometry_left_out(false, false, true, true), "a lasting draw (cull, bake) waits");
        assert!(!geometry_left_out(false, false, false, false), "depth only, screen passes, effects wait");
        // Off unless asked: the switch is read once and is not set for tests.
        let p = graphics_pending(&[&program("vertex", "geometry")], 1);
        assert!(!skips_unmade_geometry(&p));
    }

    #[test]
    fn the_blob_reads_of_the_waits_in_play_are_told_at_the_median_and_95_percent() {
        assert_eq!(wait_reads(&[]), WaitReads::default());
        // Twenty timed waits of 10 ms reading 0.0 to 1.9 ms, and one untimed.
        let mut samples: Vec<Option<(u32, u32)>> = (0..20).map(|i| Some((10_000, i * 100))).collect();
        samples.push(None);
        samples.push(Some((0, 0)));
        let reads = wait_reads(&samples);
        assert_eq!((reads.waits, reads.untimed), (22, 1));
        assert_eq!(reads.over_1_ms, 10);
        assert!((reads.read_ms[0] - 0.9).abs() < 1e-9, "{:?}", reads.read_ms);
        assert!((reads.read_ms[1] - 1.8).abs() < 1e-9, "{:?}", reads.read_ms);
        assert!((reads.share[0] - 0.09).abs() < 1e-9, "{:?}", reads.share);
        // A read longer than its wait (made before the wait began) is all of it.
        assert_eq!(wait_reads(&[Some((1_000, 5_000))]).share, [1.0, 1.0]);
    }

    #[test]
    fn the_back_off_is_off_unless_asked_and_takes_ms_or_on() {
        for off in [None, Some(""), Some("0"), Some("off"), Some(" no "), Some("soon"), Some("-5")] {
            assert_eq!(parse_warm_backoff(off), None, "{off:?}");
        }
        assert_eq!(parse_warm_backoff(Some("on")), Some(WARM_BACKOFF_DEFAULT));
        assert_eq!(parse_warm_backoff(Some("750")), Some(Duration::from_millis(750)));
        assert_eq!(parse_warm_backoff(Some(" 200 ")), Some(Duration::from_millis(200)));
        assert_eq!(parse_warm_backoff(Some("999999")), Some(Duration::from_secs(60)), "a minute at most");
        assert!(paused_at(1_000, 999));
        assert!(!paused_at(1_000, 1_000));
        assert!(!paused_at(0, 0), "never paused");
    }

    #[test]
    fn a_frame_half_again_as_slow_as_the_usual_plus_2_ms_is_slow() {
        let mut pace = Pace::default();
        let mut at = 1_000_000;
        assert!(!pace.present(at), "the first present has no frame");
        for _ in 0..64 {
            at += 20_000;
            assert!(!pace.present(at));
        }
        assert_eq!(pace.usual_us, 20_000);
        // 1.5 x 20 ms + 2 ms = 32 ms.
        assert!(!{ pace }.present(at + 32_000), "at the line");
        at += 32_001;
        assert!(pace.present(at), "past it");
        // A load of seconds is slow, and leaves the usual pace as it was.
        let usual = pace.usual_us;
        at += 3_000_000;
        assert!(pace.present(at));
        assert_eq!(pace.usual_us, usual);
        // So does a burst of presents under a millisecond apart.
        at += 500;
        assert!(!pace.present(at));
        assert_eq!(pace.usual_us, usual);
    }

    #[test]
    fn one_of_the_lane_made_in_play_is_never_counted_as_waiting() {
        let p = pending("vertex", "counted off");
        p.play_taken.store(true, Ordering::Relaxed);
        left_worker(&p);
        assert!(!p.play_taken.load(Ordering::Relaxed));
        assert!(!p.counts_for_hold.load(Ordering::Relaxed));
        // Made and released: its first draw queues it, and the lane leaves it out.
        assert!(left_for_play(&p));
        assert!(p.release_if_unasked(false));
        assert!(!left_for_play(&p));
    }

    #[test]
    fn a_worker_is_lowered_for_the_lane_made_in_play_unless_a_draw_raised_it() {
        use windows_sys::Win32::System::Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, THREAD_PRIORITY_IDLE,
            THREAD_PRIORITY_LOWEST,
        };
        assert_eq!(lowest_priority_for_class(NORMAL_PRIORITY_CLASS), THREAD_PRIORITY_LOWEST);
        assert_eq!(lowest_priority_for_class(ABOVE_NORMAL_PRIORITY_CLASS), THREAD_PRIORITY_LOWEST);
        assert_eq!(lowest_priority_for_class(HIGH_PRIORITY_CLASS), THREAD_PRIORITY_IDLE);
        let (lock, mark) = priority_slot();
        let mut lowered = 0;
        lower_for_play(&lock, &mark, || lowered += 1);
        mark.store(BOOST_RAISED, Ordering::SeqCst);
        lower_for_play(&lock, &mark, || lowered += 1);
        assert_eq!(lowered, 1);
        // After it the worker sets its usual priority again, whatever it was.
        let mut set = Vec::new();
        assert_eq!(after_made(&lock, &mark, Some(false)), None);
        assert_eq!(set_own_priority(&lock, &mark, None, false, |normal| set.push(normal)), Some(false));
        assert_eq!(set, [false]);
    }

    #[test]
    fn the_lane_made_in_play_opens_in_play_and_ends_for_a_crash_or_a_full_disk() {
        let s = |s| Some(Duration::from_secs(s));
        assert!(!play_opens(None, None));
        assert!(!play_opens(s(600), None), "the hold is not over");
        assert!(!play_opens(None, s(599)));
        assert!(!play_opens(s(29), s(120)));
        assert!(play_opens(s(30), s(40)));
        assert!(play_opens(None, s(600)), "nothing says that the render phases are built");
        assert_eq!(play_ends(0, None), None);
        assert_eq!(play_ends(0, Some(PLAY_DISK_FLOOR_BYTES)), None);
        assert!(play_ends(0, Some(PLAY_DISK_FLOOR_BYTES - 1)).is_some());
        assert!(play_ends(1, None).is_some());
        assert!(disk_free(&std::env::temp_dir()).is_some_and(|free| free > 0));
    }

    #[test]
    fn a_pipeline_the_compiler_crashed_on_once_is_left_to_its_draw() {
        let [key, other] = ["ab".repeat(16), "cd".repeat(16)];
        let [now, before] = ["0123456789abcdef", "fedcba9876543210"];
        let listed = format!("{}\n{}\n# a comment\n", strike_line(&key, now, "vs"), strike_line(&other, before, "ps"));
        assert_eq!(struck_keys(&listed, now), FxHashSet::from_iter([key]));
        assert!(struck_keys("", now).is_empty());
    }

    #[test]
    fn a_shader_not_translated_yet_passes_as_a_copy_kept_for_the_next_pipeline_only() {
        let [known, a, b] = [program("vertex", "known"), program("pixel", "a"), program("pixel", "b")];
        let _ = known.translated.set(None);
        let mut passing = Passing::default();
        let first = passing.of(&[known.clone(), a.clone()]);
        assert!(Arc::ptr_eq(&first[0], &known), "translated already: as it is");
        assert!(!Arc::ptr_eq(&first[1], &a) && first[1].hash == a.hash);
        let again = passing.of(&[known.clone(), a.clone()]);
        assert!(Arc::ptr_eq(&first[1], &again[1]), "the same copy for the next pipeline with it");
        // One that did not translate does not for the program either.
        let _ = first[1].translated.set(None);
        assert!(a.translated.get().is_none());
        passing.settle();
        assert!(matches!(a.translated.get(), Some(None)));
        passing.of(&[known, b]);
        assert_eq!(Arc::strong_count(&first[1]), 2, "let go: only this test's two are left");
    }

    #[test]
    fn pretranslate_threads_scale_with_physical_cores_and_cap_at_twelve() {
        assert_eq!(pretranslate_threads_for(1), 1);
        assert_eq!(pretranslate_threads_for(2), 2);
        assert_eq!(pretranslate_threads_for(4), 2);
        assert_eq!(pretranslate_threads_for(8), 4);
        assert_eq!(pretranslate_threads_for(12), 6);
        assert_eq!(pretranslate_threads_for(16), 8);
        assert_eq!(pretranslate_threads_for(24), 12);
        assert_eq!(pretranslate_threads_for(32), 12);
        assert_eq!(pretranslate_threads_for(64), 12);
    }

    #[test]
    fn the_hold_has_a_worker_for_each_physical_core_within_the_memory_and_the_extra_leave_after() {
        // Physical-core-aware scaling (logical / 2, capped at 16) bounded by RAM.
        assert_eq!(hold_workers_for(4, Some(15)), 3);
        assert_eq!(hold_workers_for(8, Some(15)), 4);
        assert_eq!(hold_workers_for(12, Some(31)), 6);
        assert_eq!(hold_workers_for(12, Some(15)), 6);
        assert_eq!(hold_workers_for(12, Some(23)), 6);
        assert_eq!(hold_workers_for(16, Some(31)), 8);
        assert_eq!(hold_workers_for(24, Some(31)), 12);
        assert_eq!(hold_workers_for(32, Some(31)), 16);
        assert_eq!(hold_workers_for(32, Some(63)), 16);
        assert_eq!(hold_workers_for(64, Some(255)), 16);
        assert_eq!(hold_workers_for(1, None), 2);
        for (logical, ram) in [(1, None), (4, Some(7)), (12, Some(31)), (32, Some(31)), (32, Some(127)), (128, Some(15))] {
            let steady = default_workers_for(logical, ram);
            let held = hold_workers_for(logical, ram);
            assert!(held >= steady && held <= BOOSTABLE, "logical={logical} ram={ram:?} steady={steady} held={held}");
        }
        // Workers 0..6 stay; 6..12 leave once the hold is over, not before.
        assert!(!leaves(5, 6, false));
        assert!(!leaves(6, 6, true));
        assert!(leaves(6, 6, false));
        assert!(leaves(11, 6, false));
    }

    #[test]
    fn a_preload_run_leaves_when_the_writer_has_none_queued_or_at_its_limit() {
        let s = Duration::from_secs;
        assert!(!flushed(5, s(0), s(120)));
        assert!(!flushed(5, s(119), s(120)));
        assert!(flushed(5, s(120), s(120)));
        // Not in its first second: the last blobs may not be queued yet.
        assert!(!flushed(0, Duration::from_millis(500), s(120)));
        assert!(flushed(0, s(1), s(120)));
        assert!(flushed(0, s(0), s(0)));
    }

    #[test]
    fn a_wait_is_said_only_when_long_and_in_play() {
        assert!(long_in_play(LONG_WAIT, false));
        assert!(long_in_play(Duration::from_secs(5), false));
        assert!(!long_in_play(LONG_WAIT - Duration::from_millis(1), false));
        assert!(!long_in_play(Duration::from_secs(5), true));
    }

    #[test]
    fn card_times_adds_short_splits_without_spending_the_normal_allowance() {
        let us = Duration::from_micros;
        for times in [false, true] {
            let extra = times.then_some(SplitLog::Probe);
            assert_eq!(split_log(WaitKind::Full, us(1_999), false, times), None);
            assert_eq!(split_log(WaitKind::Full, us(2_000), false, times), extra);
            assert_eq!(split_log(WaitKind::Full, us(49_999), false, times), extra);
            assert_eq!(split_log(WaitKind::Full, us(50_000), false, times), Some(SplitLog::Normal));
        }
    }

    #[test]
    fn budgeted_splits_are_probe_only_and_no_splits_are_said_during_the_hold() {
        let ms = Duration::from_millis;
        assert_eq!(split_log(WaitKind::Budgeted, ms(1), false, true), None);
        for waited in [ms(2), ms(50), ms(250)] {
            assert_eq!(split_log(WaitKind::Budgeted, waited, false, false), None);
            assert_eq!(split_log(WaitKind::Budgeted, waited, false, true), Some(SplitLog::Probe));
            for times in [false, true] {
                assert_eq!(split_log(WaitKind::Full, waited, true, times), None);
                assert_eq!(split_log(WaitKind::Budgeted, waited, true, times), None);
            }
        }
    }

    #[test]
    fn only_card_times_splits_include_shader_stages_and_hashes() {
        let p = pending("pixel", "0123456789abcdef");
        assert!(split_shaders(&p, false).is_none());
        assert_eq!(format!("{:?}", split_shaders(&p, true).unwrap()), "[pixel 0123456789abcdef]");
    }

    #[test]
    fn workers_are_raised_only_while_the_title_is_held_and_only_if_asked() {
        assert!(raised_now(true, true));
        assert!(!raised_now(false, true));
        assert!(!raised_now(true, false));
        assert!(!raised_now(false, false));
    }

    #[test]
    fn drawn_pipeline_residency_defaults_on_with_opt_out_and_commit_guard() {
        assert!(parse_keep_drawn_pipelines(None));
        assert!(parse_keep_drawn_pipelines(Some("")));
        assert!(parse_keep_drawn_pipelines(Some("1")));
        assert!(parse_keep_drawn_pipelines(Some("on")));
        assert!(!parse_keep_drawn_pipelines(Some("0")));
        assert!(!parse_keep_drawn_pipelines(Some("off")));
        assert!(!parse_keep_drawn_pipelines(Some("FALSE")));
        assert!(!parse_keep_drawn_pipelines(Some(" no ")));

        assert!(drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES - 1));
        assert!(!drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES));
        assert!(!drawn_commit_headroom_low(16 << 30));

        // Hysteresis: pauses below 4 GiB, stays paused between 4..6 GiB, resumes at >= 6 GiB.
        assert!(next_commit_low(false, DRAWN_LOW_COMMIT_HEADROOM_BYTES - 1, DRAWN_LOW_COMMIT_HEADROOM_BYTES, DRAWN_RESUME_COMMIT_HEADROOM_BYTES));
        assert!(!next_commit_low(false, DRAWN_LOW_COMMIT_HEADROOM_BYTES, DRAWN_LOW_COMMIT_HEADROOM_BYTES, DRAWN_RESUME_COMMIT_HEADROOM_BYTES));
        assert!(next_commit_low(true, DRAWN_LOW_COMMIT_HEADROOM_BYTES, DRAWN_LOW_COMMIT_HEADROOM_BYTES, DRAWN_RESUME_COMMIT_HEADROOM_BYTES));
        assert!(next_commit_low(true, DRAWN_RESUME_COMMIT_HEADROOM_BYTES - 1, DRAWN_LOW_COMMIT_HEADROOM_BYTES, DRAWN_RESUME_COMMIT_HEADROOM_BYTES));
        assert!(!next_commit_low(true, DRAWN_RESUME_COMMIT_HEADROOM_BYTES, DRAWN_LOW_COMMIT_HEADROOM_BYTES, DRAWN_RESUME_COMMIT_HEADROOM_BYTES));

        // Quad-mask variant guard uses the lower 2 GiB / 3 GiB hysteresis band.
        assert!(!next_commit_low(false, DRAWN_LOW_COMMIT_HEADROOM_BYTES - 1, QUAD_LOW_COMMIT_HEADROOM_BYTES, QUAD_RESUME_COMMIT_HEADROOM_BYTES));
        assert!(next_commit_low(false, QUAD_LOW_COMMIT_HEADROOM_BYTES - 1, QUAD_LOW_COMMIT_HEADROOM_BYTES, QUAD_RESUME_COMMIT_HEADROOM_BYTES));
        assert!(next_commit_low(true, QUAD_RESUME_COMMIT_HEADROOM_BYTES - 1, QUAD_LOW_COMMIT_HEADROOM_BYTES, QUAD_RESUME_COMMIT_HEADROOM_BYTES));
        assert!(!next_commit_low(true, QUAD_RESUME_COMMIT_HEADROOM_BYTES, QUAD_LOW_COMMIT_HEADROOM_BYTES, QUAD_RESUME_COMMIT_HEADROOM_BYTES));
    }

    #[test]
    fn warm_bad_list_expires_with_fingerprint_and_skips_comments() {
        let k_stale = "a".repeat(32);
        let k_warm = "b".repeat(32);
        let k_no_reason = "c".repeat(32);
        let k_tab = "d".repeat(32);
        let k_fp_first = "e".repeat(32);
        let k_legacy = "f".repeat(32);
        let k_bare = "1".repeat(32);
        let k_bad_tag = "2".repeat(32);

        let warm_line = format_bad_entry(&k_warm, "8899aabbccddeeff", "hung for 180 s");
        assert_eq!(warm_line.split(' ').next(), Some(k_warm.as_str()));
        let stale_line = format_bad_entry(&k_stale, "0011223344556677", "exit code: 0xc0000005");
        let no_reason_line = format_bad_entry(&k_no_reason, "8899aabbccddeeff", "");
        assert_eq!(no_reason_line, format!("{k_no_reason} fp=8899aabbccddeeff"));

        let text = format!(
            "\n   \n# comment\n   # indented comment\n\
             {stale_line}\n\
             {warm_line}\n\
             {no_reason_line}\n\
             \t{k_tab}\tfp=8899aabbccddeeff\tended the compiler\n\
             8899aabbccddeeff {k_fp_first} legacy fp-first\n\
             {k_legacy} legacy crash\n\
             {k_bare}\n\
             manual-skip-key reason\n\
             {k_bad_tag} fp=nothex reason\n"
        );

        assert_eq!(
            parse_bad_keys(&text, "8899aabbccddeeff"),
            FxHashSet::from_iter([
                k_warm,
                k_no_reason,
                k_tab,
                k_fp_first,
                k_legacy.clone(),
                k_bare.clone(),
                "manual-skip-key".to_owned(),
                k_bad_tag.clone(),
            ])
        );
        assert_eq!(
            parse_bad_keys(&text, "0011223344556677"),
            FxHashSet::from_iter([
                k_stale,
                k_legacy.clone(),
                k_bare.clone(),
                "manual-skip-key".to_owned(),
                k_bad_tag.clone(),
            ])
        );
        assert_eq!(
            parse_bad_keys(&text, "ffffffffffffffff"),
            FxHashSet::from_iter([k_legacy, k_bare, "manual-skip-key".to_owned(), k_bad_tag,])
        );
    }

    #[test]
    fn warm_fingerprint_is_stable_and_versioned() {
        let a = warm_fingerprint();
        let b = warm_fingerprint();
        assert_eq!(a.len(), 16);
        assert!(is_hex(&a, 16));
        assert_eq!(a, b);
    }

    #[test]
    fn a_first_compiler_crash_is_a_strike_that_leaves_nothing_out() {
        let key = "0123456789abcdef0123456789abcdef";
        let fp = "8899aabbccddeeff";
        let strike = strike_line(key, fp, "[\"aa\", \"bb\"]");
        // A strike alone quarantines nothing, for this reader and older ones.
        assert!(parse_bad_keys(&strike, fp).is_empty());
        assert!(has_strike(&strike, key, fp));
        // Another fingerprint or key: not the same strike.
        assert!(!has_strike(&strike, key, "0011223344556677"));
        assert!(!has_strike(&strike, "ffffffffffffffffffffffffffffffff", fp));
        // The second crash's entry, with the strike before it, lists the key.
        let both = format!("{strike}\n{}\n", format_bad_entry(key, fp, "ended the compiler in two runs"));
        assert_eq!(parse_bad_keys(&both, fp), FxHashSet::from_iter([key.to_owned()]));
    }

    #[test]
    fn quad_mask_variants_skip_wait_budget_while_normal_pipelines_keep_dropped_once_guard() {
        let b = Some(Duration::from_millis(8));
        // With REVIVE_QUAD_VARIANT_WAIT=1, an unset budget keeps the default path.
        for lasting in [false, true] {
            for is_quad in [false, true] {
                for dropped_once in [false, true] {
                    assert_eq!(budgeted_wait(lasting, is_quad, dropped_once, None, true), BudgetedWait::DefaultPath);
                }
            }
        }
        // Lasting pipelines keep the default wait path.
        assert_eq!(budgeted_wait(true, false, false, b, true), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait(true, true, false, b, true), BudgetedWait::DefaultPath);
        // Non-lasting quad_mask variants skip spending wait budget (base fallback).
        assert_eq!(budgeted_wait(false, true, false, b, true), BudgetedWait::SkipQuadVariant);
        assert_eq!(budgeted_wait(false, true, true, b, true), BudgetedWait::SkipQuadVariant);
        // Normal non-lasting pipelines spend budget once, then fall back to DefaultPath.
        assert_eq!(
            budgeted_wait(false, false, false, b, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(budgeted_wait(false, false, true, b, true), BudgetedWait::DefaultPath);
    }

    #[test]
    fn quad_mask_variants_stay_resident_only_while_commit_headroom_holds() {
        assert!(keeps_quad_variant(true, false));
        // Low Windows commit headroom pauses their retention, as the drawn pipelines'.
        assert!(!keeps_quad_variant(true, true));
        assert!(!keeps_quad_variant(false, false));
        assert!(!keeps_quad_variant(false, true));
    }

    #[test]
    fn quad_mask_variants_are_not_waited_for_by_default() {
        let b = Some(Duration::from_millis(8));
        for budget in [None, b] {
            for dropped_once in [false, true] {
                assert_eq!(budgeted_wait(false, true, dropped_once, budget, false), BudgetedWait::SkipQuadVariant);
                // A lasting variant (a bake target) keeps the default wait.
                assert_eq!(budgeted_wait(true, true, dropped_once, budget, false), BudgetedWait::DefaultPath);
            }
        }
        // Other pipelines are unchanged by it.
        assert_eq!(budgeted_wait(false, false, false, None, false), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait(true, false, false, None, false), BudgetedWait::DefaultPath);
        assert_eq!(
            budgeted_wait(false, false, false, b, false),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
    }

    #[test]
    fn blocked_time_counts_the_whole_wait_past_the_frame_budget() {
        // A title thread making a pipeline itself does not stop at `left`:
        // the counter keeps the compile past the budget, which the clamped
        // value used for the give-back would drop.
        static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
        let p = pending("pixel", "budgeted");
        let before = BLOCKED_US.load(Ordering::Relaxed);
        run_with_frame_budget(&p, &SPENT, Duration::from_millis(2), 42, |left| {
            assert!(left <= Duration::from_millis(2));
            std::thread::sleep(Duration::from_millis(20));
        });
        let added = BLOCKED_US.load(Ordering::Relaxed).saturating_sub(before);
        assert!(added >= 10_000, "only {added} us of a >=20 ms wait counted");
    }

    #[test]
    fn boost_targets_only_a_worker_making_a_pipeline_not_yet_made() {
        // No worker (queued, or a title thread makes it).
        assert_eq!(boost_target(0, false), None);
        assert_eq!(boost_target(1, false), Some(0));
        assert_eq!(boost_target(BOOSTABLE as u32, false), Some(BOOSTABLE - 1));
        // Made already: nothing to wait for.
        assert_eq!(boost_target(3, true), None);
        // Past the handles kept: left at its own priority.
        assert_eq!(boost_target(BOOSTABLE as u32 + 1, false), None);
        assert_eq!(boost_target(u32::MAX, false), None);
    }

    /// One worker's lock and mark ([`PRIORITY_LOCKS`], [`BOOSTED`]).
    fn priority_slot() -> (Mutex<()>, AtomicU8) {
        (Mutex::new(()), AtomicU8::new(BOOST_NONE))
    }

    /// Runs `f` on another thread while `lock` is held here: what it
    /// returned, or `None` if it waited for the lock (5 s).
    fn without_lock<T: Send>(lock: &Mutex<()>, f: impl FnOnce() -> T + Send) -> Option<T> {
        let held = lock.lock();
        std::thread::scope(|s| {
            let (sent, got) = std::sync::mpsc::channel();
            s.spawn(move || {
                let _ = sent.send(f());
            });
            let got = got.recv_timeout(Duration::from_secs(5)).ok();
            drop(held);
            got
        })
    }

    #[test]
    fn boost_is_raised_once_and_only_the_worker_sets_itself_back() {
        let (lock, mark) = priority_slot();
        // Not raised, and at the priority it knows: the worker keeps it,
        // without taking its lock.
        assert_eq!(without_lock(&lock, || after_made(&lock, &mark, Some(false))), Some(Some(false)));
        let kept = without_lock(&lock, || set_own_priority(&lock, &mark, Some(false), false, |_| panic!("kept")));
        assert_eq!(kept, Some(Some(false)));
        // The first waiter raises it; later ones find it marked, and leave
        // it without taking the lock.
        let mut raises = 0;
        assert!(raise_marked(&lock, &mark, || true, || {
            raises += 1;
            true
        }));
        assert_eq!(raises, 1);
        let later = without_lock(&lock, || raise_marked(&lock, &mark, || true, || panic!("raised already")));
        assert_eq!(later, Some(false));
        // Raised: the worker does not set itself back over it...
        assert_eq!(set_own_priority(&lock, &mark, None, false, |_| panic!("raised by a waiter")), None);
        // ...until done with the pipeline: forgotten, so set again before
        // the next, and only once.
        assert_eq!(after_made(&lock, &mark, Some(false)), None);
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
        assert_eq!(after_made(&lock, &mark, Some(false)), Some(false));
        let mut set = Vec::new();
        assert_eq!(set_own_priority(&lock, &mark, None, false, |normal| set.push(normal)), Some(false));
        assert_eq!(set, [false]);
        // A raise that fails (the thread is gone) leaves it unmarked.
        assert!(!raise_marked(&lock, &mark, || true, || false));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
    }

    /// Each place the worker's finishing can fall around a waiter's raise:
    /// the raise is made at most once (`raise` is `FnOnce`), never retried,
    /// and never left on a worker that no longer knows it is raised.
    #[test]
    fn a_raise_never_retries_or_outlasts_the_pipeline_it_was_for() {
        let id = worker_id(0);
        let still = |maker: &AtomicU32| boost_target(maker.load(Ordering::SeqCst), false) == Some(0);

        // Finished before the waiter took the lock: no raise, no mark.
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        drop(Making::new(&maker, id));
        assert!(!raise_marked(&lock, &mark, || still(&maker), || panic!("no raise for a pipeline given up")));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        // Finished between the waiter's mark and its look: the worker sees
        // the mark and waits for the lock; the look sees the pipeline given
        // up, so no raise, and the mark is taken back before the worker
        // gets the lock. The worker keeps the priority it knows.
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        let (did, after) = std::thread::scope(|s| {
            let mut worker = None;
            let did = raise_marked(
                &lock,
                &mark,
                || {
                    assert_eq!(mark.load(Ordering::SeqCst), BOOST_CHECKING, "checking before the look");
                    assert!(lock.try_lock().is_none(), "looked at under the lock");
                    drop(Making::new(&maker, id));
                    worker = Some(s.spawn(|| after_made(&lock, &mark, Some(false))));
                    still(&maker)
                },
                || panic!("no raise for a pipeline given up"),
            );
            (did, worker.unwrap().join().unwrap())
        });
        assert_eq!((did, after), (false, Some(false)));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        // Finished during the raise: the worker waits for the lock, then
        // clears the mark and forgets its priority, so it sets itself back
        // before its next pipeline. Raised once.
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        let mut raises = 0;
        let (did, after) = std::thread::scope(|s| {
            let mut worker = None;
            let did = raise_marked(&lock, &mark, || still(&maker), || {
                raises += 1;
                drop(Making::new(&maker, id));
                worker = Some(s.spawn(|| after_made(&lock, &mark, Some(false))));
                true
            });
            (did, worker.unwrap().join().unwrap())
        });
        assert_eq!((did, after, raises), (true, None, 1));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        // The worker setting itself below normal for a pipeline while a
        // waiter raises it for that pipeline: whichever takes the lock
        // first, it ends raised and marked.
        for worker_first in [true, false] {
            let (lock, mark) = priority_slot();
            let normal = AtomicBool::new(true);
            let set = |n: bool| normal.store(n, Ordering::SeqCst);
            let raise = || {
                normal.store(true, Ordering::SeqCst);
                true
            };
            let raised = if worker_first {
                let raised = set_own_priority(&lock, &mark, None, false, set);
                assert!(raise_marked(&lock, &mark, || true, raise));
                raised
            } else {
                assert!(raise_marked(&lock, &mark, || true, raise));
                set_own_priority(&lock, &mark, None, false, set)
            };
            assert!(
                normal.load(Ordering::SeqCst) && mark.load(Ordering::SeqCst) == BOOST_RAISED,
                "worker_first={worker_first}"
            );
            // Set back after that pipeline.
            assert_eq!(after_made(&lock, &mark, raised), None);
            assert_eq!(set_own_priority(&lock, &mark, None, false, set), Some(false));
            assert!(!normal.load(Ordering::SeqCst));
        }
    }

    /// A stale waiter provisionally checking a finished pipeline must not make
    /// a concurrent live waiter (or `boost_on_pop`) skip raising the worker for
    /// its new pipeline on the lock-free fast path.
    #[test]
    fn a_stale_waiter_checking_does_not_skip_a_live_waiter() {
        let (lock, mark) = priority_slot();
        let raises = AtomicU64::new(0);
        let (in_check_tx, in_check_rx) = std::sync::mpsc::channel();
        let (live_entered_tx, live_entered_rx) = std::sync::mpsc::channel();
        let (live_done_tx, live_done_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (stale_did, live_did) = std::thread::scope(|s| {
            let (lock, mark, raises) = (&lock, &mark, &raises);
            let stale = s.spawn(move || {
                raise_marked(
                    lock,
                    mark,
                    || {
                        in_check_tx.send(()).unwrap();
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                        false
                    },
                    || panic!("stale waiter must not raise"),
                )
            });
            in_check_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(mark.load(Ordering::SeqCst), BOOST_CHECKING);
            let live = s.spawn(move || {
                live_entered_tx.send(()).unwrap();
                let did = raise_marked(
                    lock,
                    mark,
                    || true,
                    || {
                        raises.fetch_add(1, Ordering::SeqCst);
                        true
                    },
                );
                let _ = live_done_tx.send(did);
                did
            });
            live_entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            // While `stale` holds `lock` with `mark == BOOST_CHECKING`, `live` must wait on
            // `lock` rather than returning `false` on the lock-free fast path.
            assert_eq!(
                live_done_rx.recv_timeout(Duration::from_millis(30)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout),
                "live waiter returned early while stale waiter held BOOST_CHECKING"
            );
            release_tx.send(()).unwrap();
            let live_did = live_done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(live.join().unwrap(), live_did);
            (stale.join().unwrap(), live_did)
        });
        assert!(!stale_did);
        assert!(live_did, "live waiter must raise once stale waiter rolls back");
        assert_eq!(raises.load(Ordering::SeqCst), 1);
    }

    /// A worker making pipelines one after another against a waiter that
    /// raises it all the time: while it makes one, it is marked or at the
    /// priority it knows (a raise it does not know of would be kept for
    /// good); and once nothing raises it, it is back below normal.
    #[test]
    fn raises_and_set_backs_on_one_worker_never_leave_it_raised() {
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(0);
        let normal = AtomicBool::new(false);
        let stop = AtomicBool::new(false);
        let raises = AtomicU64::new(0);
        let started = std::sync::Barrier::new(2);
        let id = worker_id(0);
        let raised = std::thread::scope(|s| {
            let waiter = s.spawn(|| {
                started.wait();
                while !stop.load(Ordering::SeqCst) {
                    let target = || boost_target(maker.load(Ordering::SeqCst), false);
                    if target() == Some(0)
                        && raise_marked(&lock, &mark, || target() == Some(0), || {
                            normal.store(true, Ordering::SeqCst);
                            true
                        })
                    {
                        raises.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
            started.wait();
            let mut raised = None;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut iter = 0u32;
            while iter < 20_000 || (raises.load(Ordering::Relaxed) == 0 && Instant::now() < deadline) {
                maker.store(id, Ordering::Release);
                raised = set_own_priority(&lock, &mark, raised, false, |n| normal.store(n, Ordering::SeqCst));
                {
                    let _making = Making::new(&maker, id);
                    if iter >= 20_000 && raises.load(Ordering::Relaxed) == 0 {
                        std::thread::yield_now();
                    }
                    let _held = lock.lock();
                    assert!(
                        mark.load(Ordering::SeqCst) == BOOST_RAISED || raised == Some(normal.load(Ordering::SeqCst)),
                        "raised without the worker knowing it"
                    );
                }
                raised = after_made(&lock, &mark, raised);
                iter += 1;
            }
            stop.store(true, Ordering::SeqCst);
            waiter.join().unwrap();
            assert!(raises.load(Ordering::Relaxed) > 0, "the waiter raised it at least once");
            raised
        });
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE, "no mark outlasts the last pipeline");
        set_own_priority(&lock, &mark, raised, false, |n| normal.store(n, Ordering::SeqCst));
        assert!(!normal.load(Ordering::SeqCst), "back below normal");
    }

    /// A waiter that looked at the maker of the pipeline it waits for, but
    /// takes the worker's lock only after that worker finished it or gave
    /// it up to another: it leaves the worker as it is.
    #[test]
    fn a_waiter_leaves_a_worker_that_finished_or_gave_up_its_pipeline() {
        let locks = [const { Mutex::new(()) }; 4];
        let marks = [const { AtomicU8::new(BOOST_NONE) }; 4];
        for switched in [false, true] {
            let p = pending("pixel", "awaited");
            p.maker.store(worker_id(2), Ordering::Release);
            let raised = Mutex::new(Vec::new());
            let did = std::thread::scope(|s| {
                let held = locks[2].lock();
                let waiter = s.spawn(|| {
                    boost_maker_in(&p, &locks, &marks, |i| {
                        raised.lock().push(i);
                        true
                    })
                });
                // Time for the waiter to look and wait for the lock; one that
                // looks later finds the same and leaves worker 2 as well.
                std::thread::sleep(Duration::from_millis(20));
                if switched {
                    // Released unasked, asked for and taken by worker 3
                    // before worker 2's guard drops.
                    let _making = Making::new(&p.maker, worker_id(2));
                    p.maker.store(worker_id(3), Ordering::Release);
                } else {
                    let _ = p.made.set(None);
                    drop(Making::new(&p.maker, worker_id(2)));
                }
                drop(held);
                waiter.join().unwrap()
            });
            let raised = raised.into_inner();
            assert_eq!(marks[2].load(Ordering::SeqCst), BOOST_NONE, "switched={switched}: worker 2 not raised");
            // A waiter that looked after the switch raises worker 3, which makes `p` now.
            assert!(raised.iter().all(|&i| switched && i == 3), "switched={switched}: {raised:?}");
            assert_eq!(did, !raised.is_empty());
            assert_eq!(p.maker.load(Ordering::Acquire), if switched { worker_id(3) } else { 0 });
            marks.iter().for_each(|m| m.store(BOOST_NONE, Ordering::SeqCst));
        }
        // Made before the first look: nothing to raise.
        let p = pending("pixel", "made");
        p.maker.store(worker_id(1), Ordering::Release);
        let _ = p.made.set(None);
        assert!(!boost_maker_in(&p, &locks, &marks, |_| panic!("made already")));
        // Past the slots: never raised.
        let past = pending("pixel", "past the slots");
        past.maker.store(worker_id(9), Ordering::Release);
        assert!(!boost_maker_in(&past, &locks, &marks, |_| panic!("no slot, no raise")));
    }

    /// A pipeline a draw asked for while it was still queued: a thread that
    /// waited for it from then (`wait_budgeted`, [`until_made`]) found no
    /// maker to raise, and might not wake again before it is made. The
    /// worker that takes it raises itself, once; the waiter then leaves it.
    #[test]
    fn a_worker_raises_itself_for_a_pipeline_asked_for_before_it_took_it() {
        let locks = [const { Mutex::new(()) }; 4];
        let boosted = [const { AtomicU8::new(BOOST_NONE) }; 4];
        let mut queue = Queue::new();
        let [asked, unasked] = [pending("pixel", "asked"), pending("vertex", "unasked")];
        // As `ready` does: the ask is marked, then the pipeline queued.
        asked.asked.store(7, Ordering::Relaxed);
        assert_eq!(queue.push(&unasked, QUEUED), Some(true));
        assert_eq!(queue.push(&asked, REQUESTED), Some(true));
        // A waiter now finds no maker.
        assert_eq!(boost_target(asked.maker.load(Ordering::Acquire), false), None);

        let first = queue.pop(2).unwrap();
        assert!(Arc::ptr_eq(&first, &asked));
        let mut raises = 0;
        assert!(
            boost_on_pop(&locks[2], &boosted[2], &first, || {
                raises += 1;
                true
            }),
            "raised at the pop"
        );
        assert_eq!(raises, 1);
        assert_eq!(boosted[2].load(Ordering::SeqCst), BOOST_RAISED);
        // The waiter's next look finds it raised already, and leaves it.
        assert_eq!(boost_target(first.maker.load(Ordering::Acquire), false), Some(2));
        assert!(!boost_maker_in(&first, &locks, &boosted, |_| panic!("raised already")));
        // Set back after it, as after a waiter's raise.
        assert_eq!(after_made(&locks[2], &boosted[2], Some(false)), None);
        assert_eq!(boosted[2].load(Ordering::SeqCst), BOOST_NONE);

        // One nothing asked for keeps the worker where it is.
        let second = queue.pop(1).unwrap();
        assert!(Arc::ptr_eq(&second, &unasked));
        assert!(!boost_on_pop(&locks[1], &boosted[1], &second, || panic!("not asked for")));
        assert_eq!(boosted[1].load(Ordering::SeqCst), BOOST_NONE);

        // One a list bound ahead of its draw is raised as one a draw asked for.
        let bound = pending("pixel", "bound ahead");
        bound.ahead.store(true, Ordering::Relaxed);
        assert_eq!(queue.push(&bound, REQUESTED), Some(true));
        let third = queue.pop(3).unwrap();
        assert!(Arc::ptr_eq(&third, &bound));
        assert!(boost_on_pop(&locks[3], &boosted[3], &third, || true), "raised at the pop");
        assert_eq!(boosted[3].load(Ordering::SeqCst), BOOST_RAISED);
        assert_eq!(third.asked.load(Ordering::Relaxed), u64::MAX, "the bind is no draw");
    }

    /// The warm manifest passes a pipeline over for its blob (`warming`
    /// decided while nothing had asked for it); a draw that asks before it is
    /// released makes the release refuse, and the pipeline is made, not left
    /// unmade for the draw waiting for it.
    #[test]
    fn a_pipeline_the_manifest_passes_over_is_made_if_a_draw_asks_meanwhile() {
        let p = pending("pixel", "warm");
        let warming = p.needs_blob_only(false);
        assert!(warming);
        let skip = super::super::manifest::warm_decision(super::super::manifest::Mode::On, warming, true, true)
            == super::super::manifest::Warm::Skip;
        assert!(skip);
        // A draw asks after the decision ([`ready`]).
        p.asked.store(3, Ordering::Relaxed);
        let made = warm_or_make(
            skip,
            || panic!("passed over undescribed"),
            || p.release_if_unasked(false),
            || Some("host pipeline"),
        );
        assert_eq!(made, Some(Some("host pipeline")));
        assert!(!p.warmed.load(Ordering::Relaxed), "not released");

        // Nothing asked: released, nothing made.
        let q = pending("pixel", "warm unasked");
        let made = warm_or_make(true, || panic!("undescribed"), || q.release_if_unasked(false), || -> Option<&str> {
            panic!("not made")
        });
        assert_eq!(made, None);
        assert!(q.warmed.load(Ordering::Relaxed));
        assert_eq!(q.queue_state.load(Ordering::Relaxed), NOT_QUEUED);

        // Passed over for its blob on disk without the manifest: the same.
        let r = pending("pixel", "on disk");
        let made = warm_or_make(
            false,
            || {
                r.asked.store(4, Ordering::Relaxed);
                (None, true)
            },
            || r.release_if_unasked(false),
            || Some("host pipeline"),
        );
        assert_eq!(made, Some(Some("host pipeline")));
        // Made or refused without being passed over: as described.
        assert_eq!(warm_or_make(false, || (Some(1), false), || panic!("no release"), || panic!("no remake")), Some(Some(1)));
        assert_eq!(warm_or_make(false, || (None::<u8>, false), || panic!("no release"), || panic!("no remake")), Some(None));
    }

    /// A pipeline passed over counts as passed over (and as skipped by the
    /// manifest, if it was) only once released: refused because a draw asked
    /// meanwhile, it is made after all and counted by neither.
    #[test]
    fn a_pipeline_passed_over_is_counted_only_once_released() {
        for (skip, released, expected) in [
            (true, true, (true, true)),
            (false, true, (true, false)),
            (true, false, (false, false)),
            (false, false, (false, false)),
        ] {
            assert_eq!(passed_over_counted(skip, released), expected, "skip={skip} released={released}");
        }
        // Refused, then made: `warm_or_make` returns what it made, so
        // `Pending::make` never reaches the count.
        let p = pending("pixel", "refused then made");
        p.asked.store(1, Ordering::Relaxed);
        assert_eq!(warm_or_make(true, || panic!("undescribed"), || p.release_if_unasked(false), || Some(1)), Some(Some(1)));
    }

    /// One kept resident (the world's load, `REVIVE_KEEP_WORLD_LOAD`, or any
    /// other reason) is not made only for its blob, so the manifest never
    /// passes it over unless the commit guard clears retention.
    #[test]
    fn a_kept_pipeline_is_never_passed_over_by_the_manifest() {
        use super::super::manifest::{Mode, Warm, warm_decision};
        let p = pending("pixel", "world load");
        p.world.store(true, Ordering::Relaxed);
        let kept = kept_under_commit_guard(p.world.load(Ordering::Relaxed), false);
        assert!(!p.needs_blob_only(kept));
        for mode in [Mode::Off, Mode::On, Mode::Verify] {
            assert_eq!(warm_decision(mode, p.needs_blob_only(kept), true, true), Warm::Normal, "{mode:?}");
        }
        let under_pressure = kept_under_commit_guard(p.world.load(Ordering::Relaxed), true);
        assert!(p.needs_blob_only(under_pressure));
        assert_eq!(warm_decision(Mode::On, p.needs_blob_only(under_pressure), true, true), Warm::Skip);
    }

    #[test]
    fn a_popped_pipeline_names_its_worker_until_it_is_done() {
        let mut queue = Queue::new();
        let [v, c] = [pending("vertex", "v"), pending("compute", "c")];
        for p in [&v, &c] {
            assert_eq!(queue.push(p, QUEUED), Some(true));
        }
        assert_eq!(v.maker.load(Ordering::Acquire), 0);
        let first = queue.pop(3).unwrap();
        assert!(Arc::ptr_eq(&first, &c));
        assert_eq!(c.maker.load(Ordering::Acquire), 4);
        assert_eq!(boost_target(c.maker.load(Ordering::Acquire), false), Some(3));
        {
            let _making = Making::new(&c.maker, worker_id(3));
        }
        assert_eq!(c.maker.load(Ordering::Acquire), 0);
        // Cleared on a panic out of `make` too.
        let second = queue.pop(0).unwrap();
        assert_eq!(second.maker.load(Ordering::Acquire), worker_id(0));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _making = Making::new(&second.maker, worker_id(0));
            panic!("make failed");
        }));
        assert!(unwound.is_err());
        assert_eq!(v.maker.load(Ordering::Acquire), 0);
    }

    /// A worker that released its pipeline unasked ([`Pending::release_if_unasked`])
    /// can see it asked for, queued and taken by another worker before its
    /// own guard drops: the guard leaves the new worker's id, so a thread
    /// waiting for the pipeline raises the worker that makes it.
    #[test]
    fn a_departing_worker_clears_only_its_own_maker() {
        let mut queue = Queue::new();
        let p = pending("pixel", "released and taken again");
        assert_eq!(queue.push(&p, QUEUED), Some(true));
        let taken = queue.pop(2).unwrap();
        {
            let _making = Making::new(&taken.maker, worker_id(2));
            assert!(taken.release_if_unasked(false));
            taken.asked.store(5, Ordering::Relaxed);
            assert_eq!(queue.push(&taken, REQUESTED), Some(true));
            let again = queue.pop(5).unwrap();
            assert!(Arc::ptr_eq(&again, &taken));
        }
        assert_eq!(taken.maker.load(Ordering::Acquire), worker_id(5), "the successor's id is kept");
        assert_eq!(boost_target(taken.maker.load(Ordering::Acquire), false), Some(5));
        // The successor's own guard clears it.
        drop(Making::new(&taken.maker, worker_id(5)));
        assert_eq!(taken.maker.load(Ordering::Acquire), 0);
    }
}

#[cfg(test)]
mod leave_out_tests {
    use super::parse_leave_out;

    #[test]
    fn parses_prefixed_and_unprefixed_hashes_case_insensitively() {
        let (hashes, invalid) = parse_leave_out(Some(
            " 0xC10E7D95D8266D2A, 0X43FC2AF1F70920F1, c10e7d95d8266d2a, ",
        ));
        assert_eq!(hashes, [
            "c10e7d95d8266d2a",
            "43fc2af1f70920f1",
        ]);
        assert!(invalid.is_empty());
    }

    #[test]
    fn reports_non_hash_tokens_and_ignores_empty_entries() {
        let (hashes, invalid) = parse_leave_out(Some(" , all,not-a-hash,0x,1234, "));
        assert!(hashes.is_empty());
        assert_eq!(invalid, ["all", "not-a-hash", "0x", "1234"]);
        assert_eq!(parse_leave_out(None), (Vec::new(), Vec::new()));
        assert_eq!(parse_leave_out(Some(" , ")), (Vec::new(), Vec::new()));
    }

    #[test]
    fn amd_glass_out_respects_override_and_rdna2_3_safety() {
        use super::amd_glass_out_for;
        // Default: RX 6000/7000 (`glass_safe = true`) keeps the glass prepass; RX 9000 / unknown skips it.
        assert!(!amd_glass_out_for(None, true));
        assert!(amd_glass_out_for(None, false));
        // Explicit overrides always win.
        assert!(!amd_glass_out_for(Some(true), false));
        assert!(amd_glass_out_for(Some(false), true));
    }

    #[test]
    fn amd_lamp_prepass_keeps_console_parity_by_default_and_honors_opt_out() {
        use super::{AMD_LAMP_PREPASS, amd_lamp_left_out_for};
        assert_eq!(AMD_LAMP_PREPASS, "3f1c61d954b46f31");
        assert!(!amd_lamp_left_out_for(None, true, false, true));
        assert!(!amd_lamp_left_out_for(None, true, true, true));
        assert!(!amd_lamp_left_out_for(None, false, false, true));
        assert!(!amd_lamp_left_out_for(None, true, false, false));
        assert!(!amd_lamp_left_out_for(Some(true), true, false, true));
        assert!(amd_lamp_left_out_for(Some(false), true, false, true));
        assert!(amd_lamp_left_out_for(Some(false), false, false, true));
        assert!(!amd_lamp_left_out_for(Some(false), true, false, false));
    }
}
