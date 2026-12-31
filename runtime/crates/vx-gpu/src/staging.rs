//! Upload memory for bytes the CPU sends to buffers in the card's memory.
//! A user cuts a piece of `n` bytes, writes the bytes into it, and queues a
//! copy out of it; the submission that takes the copy marks the piece taken
//! by its number. Pieces are cut from arenas of [`ARENA`] bytes, and an arena
//! is cut from again once nothing waits in it and the highest submission
//! that took a piece of it has finished. A piece of more than
//! [`ARENA_PIECE_MOST`] bytes is an upload buffer of its own, which the
//! caller retires once its copy is on a queue.
//!
//! Each user keeps its own [`Staging`] behind its own lock (the buffer
//! objects' uploads, `crate::shadow`; the fed heap, `crate::heapfeed`): the
//! cuts and their lifetimes are protected by that lock. An unlocked feed
//! producer can fill its reserved cut while the drain waits for it.
//!
//! The lock protects the arenas; the host's call that makes upload memory is
//! made with no lock held, since the submitting thread waits for the users'
//! locks. So [`Staging::cut`] never makes memory: where no arena has room
//! and none is free, or the piece is a buffer of its own, it says what is
//! wanted ([`Want`]). The user lets its lock go, has it made
//! ([`Want::make`]), takes the lock again and cuts the piece from what was
//! made ([`Staging::cut_with`]). An arena made by a thread that another
//! thread's arena overtook meanwhile is a spare. Idle spares go back
//! after the load ([`Staging::trim`]).
//!
//! Each user reserves the piece and its queue position together. A single
//! piece can feed several copies, each accounted for until the drain.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;

/// Publish write-combined stores on the producer before handing its
/// mapping to another thread or submitting work that consumes it.
#[inline]
pub(crate) fn store_fence() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is guaranteed on x86-64.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
}

/// Bytes of an upload arena (32 MiB; halves arena churn and keeps multi-MiB
/// streaming uploads inside pooled arenas, ported from `larpcity/larp#6738`,
/// GPL-3.0-or-later).
const ARENA: u64 = 32 << 20;
/// An upload of more than this gets a buffer of its own.
const ARENA_PIECE_MOST: u64 = 16 << 20;

/// Cache-line padded counter so concurrent staging allocations never false-share.
#[repr(align(64))]
struct PaddedCounter(AtomicU64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placement {
    CardMapped = 0,
    UploadFallback = 1,
    UploadOverBudget = 2,
}

static PLACEMENTS: [PaddedCounter; 3] = [const { PaddedCounter(AtomicU64::new(0)) }; 3];
static PLACEMENT_LOGGED: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];

fn card_mapped_staging_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("REVIVE_STAGING_CARD_MAPPED")
            .ok()
            .is_some_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "off" | "false" | "no"
                )
            })
    })
}

fn record_placement(counts: &[PaddedCounter; 3], placement: Placement) {
    counts[placement as usize].0.fetch_add(1, Relaxed);
}

fn should_log_once(flags: &[AtomicBool; 3], placement: Placement) -> bool {
    let flag = &flags[placement as usize];
    !flag.load(Relaxed) && !flag.swap(true, Relaxed)
}

/// Allocates CPU-written (write-combined), GPU-read staging memory across
/// native Windows and Wine/Proton. Prefers `GPU_UPLOAD` / NVAPI CVV card-mapped
/// VRAM whenever the adapter supports it and `within_budget()` (`cardmem::may_place`)
/// stays within the safe VRAM headroom, falling back cleanly to host `UPLOAD`.
fn allocate_staging<T>(
    card_available: bool,
    within_budget: impl FnOnce() -> bool,
    try_card: impl FnOnce() -> Option<T>,
    try_upload: impl FnOnce() -> Option<T>,
) -> Option<(T, Placement)> {
    if !card_available {
        return try_upload().map(|buf| (buf, Placement::UploadFallback));
    }
    if within_budget() {
        if let Some(buf) = try_card() {
            Some((buf, Placement::CardMapped))
        } else {
            try_upload().map(|buf| (buf, Placement::UploadFallback))
        }
    } else {
        try_upload().map(|buf| (buf, Placement::UploadOverBudget))
    }
}
/// Default idle retention window for spare upload arenas (60 s, avoiding
/// churn during brief pauses; `REVIVE_STAGING_IDLE_MS` overrides).
const IDLE_MS: u64 = 60_000;

fn parse_idle_ms(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|ms| ms.clamp(1_000, 600_000))
        .unwrap_or(IDLE_MS)
}

fn idle_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| parse_idle_ms(std::env::var("REVIVE_STAGING_IDLE_MS").ok().as_deref()))
}

/// Each spare holds 32 MiB. Shorten its idle window only under sustained
/// pressure, never extending a shorter retention selected by the user.
fn retention_ms(configured: u64, pressure: u32) -> u64 {
    if pressure >= crate::cardmem::MOST_PRESSURE {
        configured.min(1_000)
    } else if pressure >= crate::cardmem::CARD_OVER_MOST {
        configured.min(5_000)
    } else {
        configured
    }
}

/// Upload memory cut for one upload: the CPU writes the piece, and the
/// copy of the submission that takes it reads it.
pub(crate) struct Piece {
    pub(crate) buffer: ID3D12Resource,
    /// Where the piece begins in `buffer`.
    pub(crate) offset: u64,
    /// Where the CPU writes it (`buffer`'s mapping at `offset`).
    pub(crate) data: *mut u8,
    /// The arena it was cut from; none for a buffer of its own.
    pub(crate) arena: Option<usize>,
}

/// One arena of upload memory.
struct Arena<B = ID3D12Resource> {
    buffer: B,
    data: *mut u8,
    /// True only when the card-mapped allocation succeeded.
    on_card: bool,
    /// Bytes cut since it was last (re)started.
    used: u64,
    usage: Usage,
}

impl<B> Arena<B> {
    fn append(&mut self, piece: u64) -> u64 {
        let at = self.used;
        debug_assert!(at + piece <= ARENA);
        self.used += piece;
        self.usage.waiting += 1;
        self.usage.idle_since = None;
        at
    }
}

#[derive(Default)]
struct Usage {
    /// Pieces cut and not yet taken by a submission.
    waiting: u32,
    /// The highest submission that took a piece of it: it can rewind
    /// once that one has finished and nothing waits in it.
    sent_in: u64,
    idle_since: Option<u64>,
}

impl Usage {
    fn reusable(&self, finished: u64) -> bool {
        self.waiting == 0 && self.sent_in <= finished
    }

    fn expired(&mut self, finished: u64, now: u64, retention: u64) -> bool {
        self.reusable(finished)
            && now.saturating_sub(*self.idle_since.get_or_insert(now)) >= retention
    }
}

/// A user's arenas.
pub(crate) struct Staging<B = ID3D12Resource> {
    // Keep indices stable while queued pieces still refer to them.
    arenas: Vec<Option<Arena<B>>>,
    /// The arena pieces are cut from now.
    current: Option<usize>,
    /// The name its arenas are given on the host.
    name: &'static str,
    /// Told of every upload buffer made: whether an arena, and its bytes.
    made: fn(bool, u64),
}

// SAFETY: users serialize cuts and reuse. Writers own disjoint pieces
// until publication and an arena waits for all its pieces and their
// highest fence before reuse. D3D12 objects are free-threaded.
unsafe impl<B: Send> Send for Staging<B> {}

impl<B> Staging<B> {
    /// When the current arena fills, prefer the tightest unused tail over
    /// restarting a free arena (when `REVIVE_UPLOAD_TAILS=1`, ported from
    /// `skuza-oss/vodka` `60e4ffd` / `8ae22b0`, GPL-3.0-or-later).
    /// A waiting or in-flight prefix is never rewound, even for an exact fit.
    fn next_arena(&mut self, piece: u64, finished: u64, tails: bool) -> Option<usize> {
        // Remember the first reusable arena during the tail search so a miss
        // never scans the table twice under the upload lock.
        let mut free = None;
        let mut best = None;
        for (i, slot) in self.arenas.iter().enumerate() {
            let Some(a) = slot else { continue };
            if a.usage.reusable(finished) {
                free.get_or_insert(i);
                if !tails {
                    break;
                }
            } else if tails
                && a.used + piece <= ARENA
                && best.is_none_or(|(_, used)| a.used >= used)
            {
                best = Some((i, a.used));
            }
        }
        if let Some((i, _)) = best {
            return Some(i);
        }
        let i = free?;
        self.arenas[i].as_mut().unwrap().used = 0;
        Some(i)
    }

    fn has_room(&self, piece: u64) -> bool {
        self.current
            .is_some_and(|i| self.arenas[i].as_ref().unwrap().used + piece <= ARENA)
    }

    /// Select backing for the aligned cut. Keep the original length for
    /// a dedicated allocation if an arena cannot be made.
    fn prepare_cut(&mut self, len: u64) -> Result<u64, Want> {
        let (name, made) = (self.name, self.made);
        let want = |own| Want {
            len,
            own,
            name,
            made,
        };
        if len > ARENA_PIECE_MOST {
            return Err(want(true));
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            static TAILS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let tails = *TAILS
                .get_or_init(|| std::env::var_os("REVIVE_UPLOAD_TAILS").is_some_and(|v| v == "1"));
            let Some(i) = self.next_arena(piece, crate::host::finished(), tails) else {
                return Err(want(false));
            };
            self.current = Some(i);
        }
        Ok(piece)
    }

    /// A piece cut from arena `arena` (a [`Piece`]'s) is taken by
    /// submission `number`: only the highest submission's completion, with no
    /// waiting pieces, permits a rewind. Nothing for a buffer of its own.
    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {
        self.taken_many(arena, number, 1);
    }

    /// Coalesced copies account for all their original cuts at one fence.
    pub(crate) fn taken_many(&mut self, arena: Option<usize>, number: u64, cuts: u32) {
        if let Some(i) = arena {
            let usage = &mut self.arenas[i].as_mut().unwrap().usage;
            debug_assert!(cuts > 0 && cuts <= usage.waiting);
            usage.waiting = usage.waiting.saturating_sub(cuts);
            usage.sent_in = usage.sent_in.max(number);
        }
    }

    /// Takes spare arenas no upload has used for a while. Keep the current
    /// arena ready for the next cut. The caller drops the returned buffers
    /// outside its lock.
    pub(crate) fn trim(&mut self, finished: u64, now: u64) -> Vec<B> {
        let mut pressure = crate::cardmem::pressure_level();
        if pressure < crate::cardmem::CARD_OVER_MOST && crate::cardmem::above_watermark() {
            // Proactively switch idle card-mapped arenas from 60 s to 5 s retention
            // as soon as VRAM crosses the 88% residency watermark instead of waiting
            // for 16 consecutive frames past the 93.75% target.
            pressure = crate::cardmem::CARD_OVER_MOST;
        }
        let uma = pressure >= crate::cardmem::CARD_OVER_MOST && crate::host::is_uma_if_ready();
        self.trim_idle(finished, now, idle_ms(), pressure, uma)
    }

    fn trim_idle(
        &mut self,
        finished: u64,
        now: u64,
        configured: u64,
        pressure: u32,
        uma: bool,
    ) -> Vec<B> {
        let short = retention_ms(configured, pressure);
        let mut released = Vec::new();
        for (i, slot) in self.arenas.iter_mut().enumerate() {
            let Some(a) = slot else { continue };
            // Host UPLOAD on a discrete GPU cannot free local VRAM.
            let retention = if a.on_card || uma { short } else { configured };
            if Some(i) != self.current && a.usage.expired(finished, now, retention) {
                released.push(slot.take().unwrap().buffer);
            }
        }
        released
    }
}

impl Staging {
    /// No arenas yet. `name`: what its arenas are called on the host;
    /// `made`: told of each upload buffer made (whether an arena, bytes).
    pub(crate) const fn new(name: &'static str, made: fn(bool, u64)) -> Staging {
        Staging {
            arenas: Vec::new(),
            current: None,
            name,
            made,
        }
    }

    /// Upload memory for `len` bytes: from an arena, or a buffer of its own
    /// over [`ARENA_PIECE_MOST`]. Makes nothing: where that takes upload
    /// memory not yet made, what is wanted, which the caller makes with its
    /// lock let go and cuts from with [`Staging::cut_with`].
    pub(crate) fn cut(&mut self, len: u64) -> Result<Piece, Want> {
        let piece = self.prepare_cut(len)?;
        Ok(self.cut_current(piece))
    }

    /// Upload memory for `len` bytes from `made` (a [`Want`]'s, made with
    /// no lock held): a buffer of its own is the piece; an arena is added
    /// to the arenas, becomes the current one if that has no room for the
    /// piece, and the piece is cut from the current one. `Err(made)`, with
    /// nothing changed, where `made` cannot hold the piece (an arena for a
    /// piece over [`ARENA_PIECE_MOST`], a buffer of its own shorter than
    /// `len`): never for the `len` of the [`Want`] it was made for. The
    /// caller drops it with its lock let go.
    pub(crate) fn cut_with(&mut self, len: u64, made: Made) -> Result<Piece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            return Ok(Piece {
                buffer: made.buffer,
                offset: 0,
                data: made.data,
                arena: None,
            });
        }
        if len > ARENA_PIECE_MOST {
            return Err(made);
        }
        let arena = Some(Arena {
            buffer: made.buffer,
            data: made.data,
            on_card: made.on_card,
            used: 0,
            usage: Usage::default(),
        });
        let i = self
            .arenas
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.arenas.len());
        if i == self.arenas.len() {
            self.arenas.push(arena);
        } else {
            self.arenas[i] = arena;
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    /// [`Staging::cut_with`] of `made` where there is some and it holds the
    /// piece, else [`Staging::cut`]. What of `made` is not used stays in it,
    /// for the caller to drop with its lock let go.
    pub(crate) fn cut_from(&mut self, len: u64, made: &mut Option<Made>) -> Result<Piece, Want> {
        match made.take().map(|m| self.cut_with(len, m)) {
            Some(Ok(piece)) => Ok(piece),
            Some(Err(m)) => {
                *made = Some(m);
                self.cut(len)
            }
            None => self.cut(len),
        }
    }

    /// A piece of `piece` bytes (on 16) from the current arena, which has
    /// room for it.
    fn cut_current(&mut self, piece: u64) -> Piece {
        let i = self.current.expect("an arena with room is current");
        let a = self.arenas[i].as_mut().unwrap();
        let at = a.append(piece);
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        Piece {
            buffer: a.buffer.clone(),
            offset: at,
            data: unsafe { a.data.add(at as usize) },
            arena: Some(i),
        }
    }

    /// Another copy out of the piece cut from arena `arena` (a [`Piece`]'s) waits: each is
    /// [`Staging::taken`] in turn (a close's changed pages, `crate::shadow`).
    pub(crate) fn shared(&mut self, arena: Option<usize>) {
        if let Some(i) = arena {
            self.arenas[i].as_mut().unwrap().usage.waiting += 1;
        }
    }
}

/// Upload memory a [`Staging::cut`] wants made: an arena, or a buffer of
/// its own of `len` bytes.
pub(crate) struct Want {
    len: u64,
    own: bool,
    name: &'static str,
    made: fn(bool, u64),
}

impl Want {
    #[inline]
    fn bytes(&self) -> u64 {
        if self.own { self.len } else { ARENA }
    }

    /// Makes it on the host, with no lock of the user's held (the host's
    /// call may wait). `None` if the host made no upload buffer.
    pub(crate) fn make(self) -> Option<Made> {
        let host = host()?;
        let bytes = self.bytes();
        let card_ok = card_mapped_staging_enabled() && host.card_mapped_available();
        let ((buffer, data), placement) = allocate_staging(
            card_ok,
            || crate::cardmem::may_place(bytes),
            || host.card_mapped_buffer(crate::hostmem::Pool::Upload, bytes),
            || host.upload_buffer(crate::hostmem::Pool::Upload, bytes),
        )?;
        record_placement(&PLACEMENTS, placement);
        if should_log_once(&PLACEMENT_LOGGED, placement) {
            match placement {
                Placement::CardMapped => {
                    tracing::info!(
                        bytes,
                        "staging: upload arenas placed in card-mapped GPU_UPLOAD memory (said once)"
                    );
                }
                Placement::UploadFallback => {
                    tracing::info!(
                        bytes,
                        "staging: card-mapped upload allocation unavailable; using host UPLOAD memory (said once)"
                    );
                }
                Placement::UploadOverBudget => {
                    tracing::info!(
                        bytes,
                        "staging: local card memory near budget; routing upload allocation to host UPLOAD memory (said once)"
                    );
                }
            }
        }
        if !self.own {
            let name = self.name;
            crate::host::name(&buffer, || name.into());
        }
        (self.made)(!self.own, bytes);
        Some(Made {
            buffer,
            data,
            on_card: placement == Placement::CardMapped,
            own: self.own,
            len: bytes,
        })
    }
}

/// Upload memory made for a [`Want`], for [`Staging::cut_with`].
pub(crate) struct Made {
    buffer: ID3D12Resource,
    data: *mut u8,
    on_card: bool,
    own: bool,
    len: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arena(id: usize, left: u64, waiting: u32, sent_in: u64) -> Option<Arena<usize>> {
        Some(Arena {
            buffer: id,
            data: std::ptr::null_mut(),
            on_card: true,
            used: ARENA - left,
            usage: Usage {
                waiting,
                sent_in,
                idle_since: None,
            },
        })
    }

    #[test]
    fn batched_cuts_still_wait_for_unrelated_cuts_and_the_highest_fence() {
        let mut staging = Staging {
            arenas: vec![arena(0, 0, 6, 9)],
            current: None,
            name: "batched",
            made: |_, _| {},
        };
        staging.taken_many(Some(0), 12, 5);
        assert_eq!(staging.next_arena(16, 12, true), None);
        staging.taken(Some(0), 10);
        assert_eq!(staging.next_arena(16, 11, true), None);
        assert_eq!(staging.next_arena(16, 12, true), Some(0));
    }

    #[test]
    fn tightest_busy_tail_preserves_the_prefix_and_spares_the_free_arena() {
        let mut staging = Staging {
            arenas: vec![
                arena(0, 0, 0, 8),
                None,
                arena(2, 128, 1, 7),
                arena(3, 48, 0, 10),
            ],
            current: Some(0),
            name: "tail test",
            made: |_, _| {},
        };
        let i = staging.next_arena(32, 8, true).unwrap();
        assert_eq!(i, 3);
        let tail = staging.arenas[i].as_mut().unwrap();
        assert_eq!(tail.append(32), ARENA - 48);
        assert_eq!(tail.append(16), ARENA - 16);
        assert_eq!(tail.used, ARENA);
        assert_eq!(tail.usage.waiting, 2);
        assert_eq!(tail.usage.sent_in, 10);
        assert_eq!(staging.arenas[0].as_ref().unwrap().used, ARENA);
        assert_eq!(staging.next_arena(128, 8, true), Some(2));
        assert_eq!(staging.next_arena(128, 8, false), Some(0));
        assert_eq!(staging.arenas[0].as_ref().unwrap().used, 0);
    }

    #[test]
    fn tail_miss_only_rewinds_the_first_free_slot_and_ties_keep_the_last_fit() {
        let mut staging = Staging {
            arenas: vec![
                None,
                arena(1, 8, 0, 2),
                arena(2, 32, 0, 4),
                arena(3, 64, 0, 1),
                arena(4, 32, 1, 0),
            ],
            current: None,
            name: "tail selection",
            made: |_, _| {},
        };
        assert_eq!(staging.next_arena(32, 2, true), Some(4));
        assert_eq!(staging.arenas[1].as_ref().unwrap().used, ARENA - 8);
        assert_eq!(staging.next_arena(48, 2, true), Some(1));
        assert_eq!(staging.arenas[1].as_ref().unwrap().used, 0);
        for (i, left) in [(2, 32), (3, 64), (4, 32)] {
            assert_eq!(staging.arenas[i].as_ref().unwrap().used, ARENA - left);
        }
    }

    #[test]
    fn tail_waits_for_all_cuts_and_the_highest_fence_before_rewind_or_trim() {
        let mut staging = Staging {
            arenas: vec![arena(0, 32, 1, 12)],
            current: None,
            name: "tail test",
            made: |_, _| {},
        };
        assert_eq!(staging.next_arena(32, 12, true), Some(0));
        assert_eq!(staging.arenas[0].as_mut().unwrap().append(32), ARENA - 32);
        staging.taken(Some(0), 16);
        assert_eq!(staging.next_arena(16, 12, true), None);
        assert!(staging.trim(12, 0).is_empty());
        staging.taken(Some(0), 14);
        assert_eq!(staging.next_arena(16, 15, true), None);
        assert!(staging.trim(15, IDLE_MS).is_empty());
        assert_eq!(staging.arenas[0].as_ref().unwrap().used, ARENA);
        assert_eq!(staging.next_arena(16, 16, true), Some(0));
        let a = staging.arenas[0].as_mut().unwrap();
        assert_eq!(a.append(16), 0);
        staging.taken(Some(0), 17);
        assert!(staging.trim(17, IDLE_MS).is_empty());
        assert_eq!(staging.trim(17, 2 * IDLE_MS), [0]);
    }

    #[test]
    fn parse_idle_ms_clamps_and_defaults() {
        assert_eq!(parse_idle_ms(None), IDLE_MS);
        assert_eq!(parse_idle_ms(Some("")), IDLE_MS);
        assert_eq!(parse_idle_ms(Some("bogus")), IDLE_MS);
        assert_eq!(parse_idle_ms(Some("0")), 1_000);
        assert_eq!(parse_idle_ms(Some("500")), 1_000);
        assert_eq!(parse_idle_ms(Some("5000")), 5_000);
        assert_eq!(parse_idle_ms(Some(" 60000 ")), 60_000);
        assert_eq!(parse_idle_ms(Some("9999999")), 600_000);
    }

    #[test]
    fn a_spare_waits_for_every_piece_and_its_last_submission() {
        let mut usage = Usage {
            waiting: 1,
            sent_in: 12,
            idle_since: None,
        };
        assert!(!usage.expired(12, 0, IDLE_MS));
        assert!(!usage.expired(12, IDLE_MS, IDLE_MS));
        usage.waiting = 0;
        usage.sent_in = 14;
        assert!(!usage.expired(13, 2 * IDLE_MS, IDLE_MS));
        let idle_since = 3 * IDLE_MS;
        assert!(!usage.expired(14, idle_since, IDLE_MS));
        assert!(!usage.expired(14, idle_since + IDLE_MS - 1, IDLE_MS));
        assert!(usage.expired(14, idle_since + IDLE_MS, IDLE_MS));
    }

    #[test]
    fn pressure_shortens_only_longer_idle_windows() {
        assert_eq!(retention_ms(IDLE_MS, 0), IDLE_MS);
        assert_eq!(retention_ms(IDLE_MS, 1), IDLE_MS);
        assert_eq!(retention_ms(IDLE_MS, 2), 5_000);
        assert_eq!(retention_ms(IDLE_MS, 3), 5_000);
        assert_eq!(retention_ms(IDLE_MS, 4), 1_000);
        assert_eq!(retention_ms(2_000, 2), 2_000);
    }

    #[test]
    fn pressure_reclaims_only_idle_completed_spares() {
        let mut staging = Staging {
            arenas: vec![
                arena(0, 0, 0, 7),
                arena(1, 0, 1, 7),
                arena(2, 0, 0, 8),
                arena(3, 0, 0, 7),
            ],
            current: Some(3),
            name: "pressure",
            made: |_, _| {},
        };
        assert!(staging.trim_idle(7, 0, IDLE_MS, 0, false).is_empty());
        assert!(staging.trim_idle(7, 999, IDLE_MS, 4, false).is_empty());
        assert!(staging.trim_idle(7, 1_000, IDLE_MS, 0, false).is_empty());
        assert_eq!(staging.trim_idle(7, 1_000, IDLE_MS, 4, false), [0]);
        assert!(staging.arenas[0].is_none());
        assert!(staging.trim_idle(8, 2_000, IDLE_MS, 4, false).is_empty());
        staging.taken(Some(1), 9);
        assert_eq!(staging.trim_idle(8, 3_000, IDLE_MS, 4, false), [2]);
        assert!(staging.trim_idle(9, 4_000, IDLE_MS, 4, false).is_empty());
        assert_eq!(staging.trim_idle(9, 5_000, IDLE_MS, 4, false), [1]);
        assert_eq!(staging.arenas[3].as_ref().unwrap().buffer, 3);
    }

    #[test]
    fn pressure_only_trims_card_or_unified_backing_early() {
        for uma in [false, true] {
            let mut staging = Staging {
                arenas: vec![arena(0, 0, 0, 7), arena(1, 0, 0, 7)],
                current: None,
                name: "mixed placement",
                made: |_, _| {},
            };
            staging.arenas[1].as_mut().unwrap().on_card = false;
            assert!(staging.trim_idle(7, 0, IDLE_MS, 4, uma).is_empty());
            let freed = staging.trim_idle(7, 1_000, IDLE_MS, 4, uma);
            if uma {
                assert_eq!(freed, [0, 1]);
            } else {
                assert_eq!(freed, [0]);
                assert!(
                    staging
                        .trim_idle(7, IDLE_MS - 1, IDLE_MS, 4, uma)
                        .is_empty()
                );
                assert_eq!(staging.trim_idle(7, IDLE_MS, IDLE_MS, 4, uma), [1]);
            }
        }
    }

    #[test]
    #[ignore = "requires D3D12 upload buffers"]
    fn trimming_a_spare_preserves_the_indices_of_queued_uploads() {
        let mut staging = Staging::new("test upload", |_, _| {});
        let make = || {
            Want {
                len: ARENA_PIECE_MOST,
                own: false,
                name: "test upload",
                made: |_, _| {},
            }
            .make()
            .unwrap()
        };
        let first = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        for _ in 1..ARENA / ARENA_PIECE_MOST {
            let piece = staging.cut(ARENA_PIECE_MOST).ok().unwrap();
            staging.taken(piece.arena, 7);
        }
        let active = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(first.arena, Some(0));
        assert_eq!(active.arena, Some(1));

        assert!(staging.trim(7, IDLE_MS).is_empty());
        staging.taken(first.arena, 8);
        assert!(staging.trim(7, IDLE_MS * 2).is_empty());
        assert!(staging.trim(8, IDLE_MS * 3).is_empty());
        let released = staging.trim(8, IDLE_MS * 4);
        assert_eq!(released.as_slice(), &[first.buffer]);
        assert!(staging.arenas[0].is_none());
        staging.taken(active.arena, 9);
        let _ = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(staging.arenas.len(), 2);
        assert_eq!(staging.arenas[1].as_ref().unwrap().usage.sent_in, 9);
    }

    #[test]
    fn allocate_staging_prefers_card_mapped_within_budget_and_falls_back_cleanly() {
        let mut fallback_called = false;
        let got = allocate_staging(
            true,
            || true,
            || Some("card"),
            || {
                fallback_called = true;
                Some("upload")
            },
        );
        assert_eq!(got, Some(("card", Placement::CardMapped)));
        assert!(!fallback_called);

        let got = allocate_staging(true, || true, || None, || Some("upload"));
        assert_eq!(got, Some(("upload", Placement::UploadFallback)));

        let mut card_called = false;
        let got = allocate_staging(
            true,
            || false,
            || {
                card_called = true;
                Some("card")
            },
            || Some("upload"),
        );
        assert_eq!(got, Some(("upload", Placement::UploadOverBudget)));
        assert!(!card_called);

        let mut budget_called = false;
        let got = allocate_staging(
            false,
            || {
                budget_called = true;
                true
            },
            || Some("card"),
            || Some("upload"),
        );
        assert_eq!(got, Some(("upload", Placement::UploadFallback)));
        assert!(
            !budget_called,
            "unavailable card-mapped path must not charge cardmem budget"
        );
    }

    #[test]
    fn staging_cut_requests_32mib_arenas_and_16mib_piece_threshold() {
        assert_eq!(ARENA, 32 << 20);
        assert_eq!(ARENA_PIECE_MOST, 16 << 20);
        assert!(std::mem::align_of::<PaddedCounter>() >= 64);
        let mut staging = Staging::new("test upload", |_, _| {});
        let Err(arena_edge) = staging.cut(ARENA_PIECE_MOST) else {
            panic!("empty staging must request an arena at ARENA_PIECE_MOST");
        };
        assert!(!arena_edge.own);
        assert_eq!(arena_edge.bytes(), ARENA);

        let Err(own_edge) = staging.cut(ARENA_PIECE_MOST + 1) else {
            panic!("staging must request its own buffer above ARENA_PIECE_MOST");
        };
        assert!(own_edge.own);
        assert_eq!(own_edge.bytes(), ARENA_PIECE_MOST + 1);
    }

    #[test]
    #[ignore = "D3D12 RX 9070 XT benchmark: GPU_UPLOAD (ReBAR VRAM) vs UPLOAD (PCIe RAM) staging copy bandwidth"]
    fn bench_staging_gpu_upload_vs_upload() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        use windows::core::Interface;

        let Some(host) = host() else {
            eprintln!("staging benchmark skipped (no D3D12 host)");
            return;
        };
        if !host.card_mapped_available() {
            eprintln!("staging benchmark skipped (GPU_UPLOAD / ReBAR unavailable)");
            return;
        }
        const BYTES: u64 = 16 << 20; // 16 MiB staging copy
        let (card_src, card_ptr) = host
            .card_mapped_buffer(crate::hostmem::Pool::Upload, BYTES)
            .expect("GPU_UPLOAD buffer");
        let (pcie_src, pcie_ptr) = host
            .upload_buffer(crate::hostmem::Pool::Upload, BYTES)
            .expect("UPLOAD buffer");
        let dst = host
            .uav_buffer(crate::hostmem::Pool::Upload, BYTES)
            .expect("DEFAULT dst buffer");

        // SAFETY: both pointers are mapped for BYTES bytes.
        unsafe {
            std::ptr::write_bytes(card_ptr, 0x3C, BYTES as usize);
            std::ptr::write_bytes(pcie_ptr, 0x3C, BYTES as usize);
        }

        // SAFETY: real D3D12 timestamp measurement of GPU CopyBufferRegion on RX 9070 XT.
        unsafe {
            let queue: ID3D12CommandQueue = host
                .device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let freq = queue.GetTimestampFrequency().unwrap();
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            let mut qheap: Option<ID3D12QueryHeap> = None;
            host.device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: 4,
                        NodeMask: 0,
                    },
                    &mut qheap,
                )
                .unwrap();
            let qheap = qheap.unwrap();
            let ts_buf = host
                .read_back_buffer(crate::hostmem::Pool::Upload, 256)
                .unwrap();
            let mut ts_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            ts_buf.Map(0, None, Some(&mut ts_ptr)).unwrap();

            let alloc: ID3D12CommandAllocator = host
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = host
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();

            const REPS: usize = 8;
            list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for _ in 0..REPS {
                list.CopyBufferRegion(&dst, 0, &pcie_src, 0, BYTES);
            }
            list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);

            list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 2);
            for _ in 0..REPS {
                list.CopyBufferRegion(&dst, 0, &card_src, 0, BYTES);
            }
            list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 3);
            list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 4, &ts_buf, 0);
            list.Close().unwrap();

            let cl: ID3D12CommandList = list.cast().unwrap();
            let mut pcie_samples = Vec::new();
            let mut card_samples = Vec::new();
            let mut fence_val = 0u64;
            for iter in 0..8 {
                queue.ExecuteCommandLists(&[Some(cl.clone())]);
                fence_val += 1;
                queue.Signal(&fence, fence_val).unwrap();
                fence.SetEventOnCompletion(fence_val, event).unwrap();
                assert_eq!(
                    WaitForSingleObject(event, INFINITE),
                    windows::Win32::Foundation::WAIT_OBJECT_0
                );
                let ts = std::slice::from_raw_parts(ts_ptr.cast::<u64>(), 4);
                let pcie_us = ts[1].saturating_sub(ts[0]) as f64 * 1e6 / freq as f64;
                let card_us = ts[3].saturating_sub(ts[2]) as f64 * 1e6 / freq as f64;
                if iter >= 2 {
                    pcie_samples.push(pcie_us);
                    card_samples.push(card_us);
                }
            }
            ts_buf.Unmap(0, None);
            let _ = windows::Win32::Foundation::CloseHandle(event);
            pcie_samples.sort_by(f64::total_cmp);
            card_samples.sort_by(f64::total_cmp);
            let pcie_med = pcie_samples[pcie_samples.len() / 2];
            let card_med = card_samples[card_samples.len() / 2];
            let total_gb = (BYTES as f64 * REPS as f64) / (1024.0 * 1024.0 * 1024.0);
            let pcie_gbs = total_gb / (pcie_med * 1e-6);
            let card_gbs = total_gb / (card_med * 1e-6);
            eprintln!(
                "staging GPU CopyBufferRegion ({REPS}x16 MiB = 128 MiB on RX 9070 XT): UPLOAD(PCIe)={pcie_med:.1} us ({pcie_gbs:.1} GB/s) vs GPU_UPLOAD(ReBAR VRAM)={card_med:.1} us ({card_gbs:.1} GB/s), speedup={:.2}x",
                pcie_med / card_med.max(0.01),
            );
        }
    }
}
