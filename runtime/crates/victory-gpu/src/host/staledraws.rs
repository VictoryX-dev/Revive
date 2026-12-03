//! Diagnostics (`VICTORY_STALE_DRAWS=1`, diagnostics builds; off by
//! default): draws whose geometry, as the card will read it, is not what the
//! title's memory holds now. Why: boats and other objects drawn with huge
//! stretched triangles (and wrong textures) for minutes while an area loads
//! (runs of 2026-11-29), with up to 8 MB a frame of title memory read as
//! zeros by our copies in those moments because its pages were not mapped.
//!
//! How vertex and index data reach the card in this runtime:
//!
//! - Console vertex shaders mostly fetch their vertices themselves. The
//!   translated shader reads buffer views the title put in descriptor tables
//!   (typed, raw, or structured views made raw where they can be:
//!   `crate::draw::State::tables` and `readable`), root views
//!   (`root_view`, `root_srv_table`), or views it picks out of the heap by
//!   an index it computes (`heap_buffers`: every buffer view of the heap is
//!   made ready once a frame, not per draw). A few pipelines use the input
//!   assembler (`IASetVertexBuffers` in `State::prepare_for`); index buffers
//!   are the title's `IASetIndexBuffer` views, bound there too.
//! - Every such view is made on the host copy of the title buffer it views
//!   (`crate::descriptor::host::buffer_copy`: the buffer's [`Shadow`], or a
//!   copy of the view's own bytes, `crate::shadow::exact`, for a view that
//!   begins off its copy's elements), and the draw records a refresh of the
//!   range it reads (`Shadow::refresh` → `HostList::defer_refresh`, a
//!   `Step::Refresh` among the list's steps).
//! - At submission (`Host::submit`) the refreshes run: each asks the write
//!   watch or the guards which 64 KiB pages the title wrote since the copy
//!   took them (`Shadow::update`, `copy_stale`) and takes those pages. A copy
//!   in the PC's memory is what the card reads, over the bus. A copy in the
//!   card's memory gets the changed offsets marked, and they go up ahead of
//!   the lists (`Host::card_before`, `send::take`): out of its CPU side, or,
//!   for one without (`VICTORY_CARD_READONLY_DIRECT`), out of title memory
//!   itself at that moment. Renderer port 1 places buffers in a view of ours
//!   of the title's section: the card reads the pages that view shows, and
//!   nothing is copied. Wherever title pages are not mapped when read, the
//!   copy or the send gets zeros (`copy_mapped`).
//!
//! So the look is taken when a submission is prepared, after its refreshes
//! have run and its sends are taken, before its lists go to the card
//! ([`prepared`]), for the buffers its sampled draws read (vertex-fetch
//! views and index buffers; nothing a shader writes). What the card reads:
//! for a copy in the PC's memory its bytes, read there and then; for title
//! memory in place through port 1, the bytes of our view; for copies in the
//! card's memory (and windows in card memory the CPU maps, which it reads
//! only slowly) the card's own bytes, read back by a list of ours sent right
//! behind the submission's lists ([`send`]), compared with title memory as
//! it was when the submission was prepared. A mismatch is put in one class
//! by what the card reads ((a) zeros, (b) other bytes, (c) title pages not
//! mapped there at all) and in one by what will become of it ((d) taken in
//! this submission and still not the title's, (e) not taken, and the watch
//! knows of no write since: nothing will ever bring it up to date, or told
//! since: the next refresh takes it).
//!
//! The cost is capped: a few hundred draws a second ([`DRAWS_A_SECOND`]),
//! a few MB of compares a second ([`BYTES_A_SECOND`]), at most
//! [`MOST_A_READ`] of each read. With the switch off nothing of this runs
//! and the draws' paths ask one flag.

#![cfg_attr(not(feature = "diagnostics"), allow(dead_code))]

#[cfg(feature = "diagnostics")]
use super::*;
#[cfg(feature = "diagnostics")]
use crate::shadow::Shadow;
#[cfg(feature = "diagnostics")]
use std::sync::atomic::AtomicU64;

/// The part compared on its own (the kernel's page).
pub(crate) const PART: usize = 4096;
/// The write watch's page.
const PAGE: usize = 64 << 10;
/// Draws sampled a second, at most.
pub(crate) const DRAWS_A_SECOND: u64 = 300;
/// Bytes compared a second, at most.
pub(crate) const BYTES_A_SECOND: u64 = 4 << 20;
/// Bytes of one read compared, at most.
pub(crate) const MOST_A_READ: usize = 256 << 10;
/// Bytes read back from the card per submission, at most.
const MOST_READ_BACK: usize = 1 << 20;
/// Example lines per line period, at most.
const EXAMPLES: u32 = 10;
/// How often the summary line comes, in milliseconds.
const LINE_MS: u64 = 5000;

/// DXGI's 16- and 32-bit index formats.
pub(crate) const INDEX_16: u32 = 57;
pub(crate) const INDEX_32: u32 = 42;
/// DXGI's three-float format: a typed view of it is taken for positions.
pub(crate) const FLOAT3: u32 = 6;

/// What a compared range of the card's bytes is against title memory's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Diff {
    /// Parts compared (title pages mapped).
    pub(crate) parts: u32,
    /// Parts that differ where the card's bytes are all zeros.
    pub(crate) zero_parts: u32,
    /// Parts that differ otherwise.
    pub(crate) other_parts: u32,
    /// Bytes whose title pages are not mapped (not compared).
    pub(crate) unmapped: u64,
    /// Bytes that differ.
    pub(crate) bytes: u64,
    /// Offsets of the first differing byte and past the last.
    pub(crate) first: Option<usize>,
    pub(crate) last: usize,
    /// The title addresses of the 64 KiB pages with a differing byte (at
    /// most 16).
    pub(crate) pages: Vec<usize>,
}

/// What the card reads, by class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Content {
    /// Title memory's bytes.
    Same,
    /// (a) zeros where title memory has data (in a part at least).
    Zeros,
    /// (b) other bytes.
    Other,
    /// (c) the title's pages are not mapped where the draw reads (no other
    /// difference).
    Unmapped,
}

impl Diff {
    pub(crate) fn content(&self) -> Content {
        if self.zero_parts > 0 {
            Content::Zeros
        } else if self.other_parts > 0 {
            Content::Other
        } else if self.unmapped > 0 {
            Content::Unmapped
        } else {
            Content::Same
        }
    }
}

/// The 4 KiB parts of the address space that `[at, at + len)` touches.
pub(crate) fn parts_of(at: usize, len: usize) -> usize {
    if len == 0 {
        0
    } else {
        (at + len).div_ceil(PART) - at / PART
    }
}

/// Compares `held` (what the card reads) with `title` (title memory), both
/// from title address `at` on, part by part; `unmapped[k]` says whether the
/// `k`-th part ([`parts_of`]) is not mapped in title memory (then it is not
/// compared).
pub(crate) fn compare(at: usize, title: &[u8], held: &[u8], unmapped: &[bool]) -> Diff {
    let n = title.len().min(held.len());
    let mut d = Diff::default();
    let (mut a, mut k) = (0, 0);
    while a < n {
        let b = (((at + a) / PART + 1) * PART - at).min(n);
        if unmapped.get(k).copied().unwrap_or(false) {
            d.unmapped += (b - a) as u64;
        } else {
            d.parts += 1;
            let (t, h) = (&title[a..b], &held[a..b]);
            if t != h {
                let differ = |(x, y): (&u8, &u8)| x != y;
                let first = t.iter().zip(h).position(differ).unwrap_or(0);
                let last = t.iter().zip(h).rposition(differ).unwrap_or(0);
                d.bytes += t.iter().zip(h).filter(|p| differ(*p)).count() as u64;
                d.first.get_or_insert(a + first);
                d.last = a + last + 1;
                if h.iter().all(|&x| x == 0) {
                    d.zero_parts += 1;
                } else {
                    d.other_parts += 1;
                }
                let page = (at + a) / PAGE * PAGE;
                if d.pages.last() != Some(&page) && d.pages.len() < 16 {
                    d.pages.push(page);
                }
            }
        }
        a = b;
        k += 1;
    }
    d
}

/// What will become of a mismatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fate {
    /// The watch knows of a write after the copy took the page: the next
    /// refresh takes it.
    Told,
    /// (d) the copy took the page in this submission and still differs.
    TakenNow,
    /// (d) as well: the memory is not watched, every refresh copies the
    /// range whole, and this one did.
    Whole,
    /// (e) no copy at all (title memory in place): nothing ever takes it.
    InPlace,
    /// (e) not taken in this submission, and the watch knows of no write
    /// since it was: nothing will bring it up to date.
    Never,
}

impl Fate {
    /// The worse of two (the one to tell of).
    pub(crate) fn worse(self, other: Fate) -> Fate {
        let rank = |f: Fate| match f {
            Fate::Told => 0,
            Fate::Whole => 1,
            Fate::TakenNow => 2,
            Fate::InPlace => 3,
            Fate::Never => 4,
        };
        if rank(other) > rank(self) {
            other
        } else {
            self
        }
    }

    /// Its letter in the line.
    pub(crate) fn letter(self) -> &'static str {
        match self {
            Fate::Told => "told",
            Fate::TakenNow | Fate::Whole => "d",
            Fate::InPlace | Fate::Never => "e",
        }
    }
}

/// The fate of a page that differs: `taken`, the asking after which the copy
/// took it (0: never); `began`, the last asking when the submission began
/// to be prepared; `told`, whether the watch knows of a write to it after
/// `taken`.
pub(crate) fn fate(in_place: bool, whole: bool, taken: u64, began: u64, told: bool) -> Fate {
    if in_place {
        Fate::InPlace
    } else if told {
        Fate::Told
    } else if whole {
        Fate::Whole
    } else if taken > began {
        Fate::TakenNow
    } else {
        Fate::Never
    }
}

/// Of the indices in `bytes` (`format`: [`INDEX_16`] or [`INDEX_32`],
/// little-endian), with `base` added: how many there are, how many are at
/// or past `elements`, and the largest. The cut values (all ones) are not
/// indices. `None` for another format.
pub(crate) fn indices_past(
    bytes: &[u8],
    format: u32,
    base: i32,
    elements: u64,
) -> Option<(u64, u64, i64)> {
    let (size, cut) = match format {
        INDEX_16 => (2, u64::from(u16::MAX)),
        INDEX_32 => (4, u64::from(u32::MAX)),
        _ => return None,
    };
    let (mut n, mut past, mut most) = (0u64, 0u64, i64::MIN);
    for word in bytes.chunks_exact(size) {
        let raw = if size == 2 {
            u64::from(u16::from_le_bytes([word[0], word[1]]))
        } else {
            u64::from(u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        };
        if raw == cut {
            continue;
        }
        let index = raw as i64 + i64::from(base);
        n += 1;
        most = most.max(index);
        if index < 0 || index as u64 >= elements {
            past += 1;
        }
    }
    Some((n, past, most))
}

/// Of the three-float elements `stride` bytes apart in `held` (what the card
/// reads), how many lie wildly off the box of the same elements in `title`:
/// not finite, or farther from the box than four times its size. And how
/// many were looked at. Nothing when the title's elements give no box.
pub(crate) fn wild_positions(title: &[u8], held: &[u8], stride: usize) -> (u64, u64) {
    if stride < 12 {
        return (0, 0);
    }
    let float = |b: &[u8], k: usize| f32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]]);
    let point = |b: &[u8], at: usize| [float(b, at), float(b, at + 4), float(b, at + 8)];
    let n = title.len().min(held.len());
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    let mut any = false;
    let mut at = 0;
    while at + 12 <= n {
        let p = point(title, at);
        if p.iter().all(|v| v.is_finite() && v.abs() < 1e7) {
            any = true;
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        at += stride;
    }
    if !any {
        return (0, 0);
    }
    let size = (0..3).map(|i| hi[i] - lo[i]).fold(1.0f32, f32::max);
    let (mut wild, mut looked) = (0, 0);
    let mut at = 0;
    while at + 12 <= n {
        let p = point(held, at);
        looked += 1;
        if p.iter()
            .enumerate()
            .any(|(i, v)| !v.is_finite() || *v < lo[i] - 4.0 * size || *v > hi[i] + 4.0 * size)
        {
            wild += 1;
        }
        at += stride;
    }
    (wild, looked)
}

/// Which `MOST_A_READ` window of a read of `len` bytes at `address` the
/// `turn`-th look compares: the read whole if it is short enough, else
/// windows on 4 KiB lines in turn.
pub(crate) fn window(address: usize, len: usize, turn: usize) -> (usize, usize) {
    if len <= MOST_A_READ {
        return (address, address + len);
    }
    let windows = len.div_ceil(MOST_A_READ);
    let from = (address + (turn % windows) * MOST_A_READ) / PART * PART;
    let from = from.max(address);
    (from, (from + MOST_A_READ).min(address + len))
}

/// What a sampled draw reads, by kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The index buffer (DXGI format).
    Index { format: u32 },
    /// A vertex buffer the input assembler reads.
    Vertex { slot: u8, stride: u32 },
    /// A buffer view in a table: structure stride, raw, host format,
    /// elements.
    View {
        stride: u32,
        raw: bool,
        format: u32,
        elements: u64,
    },
    /// A root view.
    Root,
    /// The arguments of an indirect draw (`VICTORY_GEOMETRY_TRACE`).
    Arguments,
}

impl Kind {
    #[cfg(feature = "diagnostics")]
    fn text(self) -> String {
        match self {
            Kind::Index { format } => format!(
                "the index buffer ({})",
                match format {
                    INDEX_16 => "16-bit".to_owned(),
                    INDEX_32 => "32-bit".to_owned(),
                    f => format!("format {f}"),
                }
            ),
            Kind::Vertex { slot, stride } => {
                format!("vertex buffer slot {slot} of the input assembler (stride {stride})")
            }
            Kind::View {
                stride,
                raw,
                format,
                elements,
            } => {
                let shape = if raw {
                    "raw".to_owned()
                } else if stride > 0 {
                    format!("structured, stride {stride}")
                } else {
                    format!("typed, format {format}")
                };
                format!(
                    "a buffer view in a table ({shape}, {elements} elements{})",
                    if crate::descriptor::host::raw_twins_on() {
                        "; raw twins on"
                    } else {
                        ""
                    }
                )
            }
            Kind::Root => "a root view (all that is left of its buffer)".to_owned(),
            Kind::Arguments => "the arguments of an indirect draw".to_owned(),
        }
    }

    /// The elements a vertex-fetch read holds, where that is known: a typed
    /// view's (how console shaders fetch vertices) or an input assembler
    /// buffer's. A structured or raw view may hold anything.
    pub(super) fn elements(self, len: u64) -> Option<u64> {
        match self {
            Kind::View {
                raw: false,
                stride: 0,
                elements,
                ..
            } if elements > 0 => Some(elements),
            Kind::Vertex { stride, .. } if stride > 0 => Some(len / u64::from(stride)),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// The runtime's part (diagnostics builds).

/// Whether draws are sampled and their reads gathered: for the detector
/// ([`compares`]) or for `VICTORY_GEOMETRY_TRACE` ([`super::geomtrace`]),
/// which looks at the same samples.
#[cfg(feature = "diagnostics")]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| compares() || super::geomtrace::on())
}

/// Draws sampled a second, at most: [`DRAWS_A_SECOND`], or what
/// `VICTORY_GEOMETRY_TRACE` asks for if that is more.
#[cfg(feature = "diagnostics")]
fn draws_a_second() -> u64 {
    if super::geomtrace::on() { DRAWS_A_SECOND.max(super::geomtrace::draws_a_second()) } else { DRAWS_A_SECOND }
}

/// Whether the detector is on (`VICTORY_STALE_DRAWS=1`).
#[cfg(feature = "diagnostics")]
pub(crate) fn compares() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_STALE_DRAWS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                draws_a_second = DRAWS_A_SECOND,
                mb_a_second = BYTES_A_SECOND >> 20,
                kb_a_read = MOST_A_READ >> 10,
                "stale draws (VICTORY_STALE_DRAWS=1): draws whose vertex or index data, as the card reads it, is not title memory's are looked for"
            );
        }
        on
    })
}

/// A range a sampled draw reads.
#[cfg(feature = "diagnostics")]
pub(crate) struct Read {
    pub(super) shadow: std::sync::Arc<Shadow>,
    pub(super) address: u64,
    pub(super) len: u64,
    pub(super) kind: Kind,
}

/// A sampled draw, kept in its list until the list is submitted.
#[cfg(feature = "diagnostics")]
pub(crate) struct Sample {
    pub(super) pipeline: String,
    pub(super) reads: Vec<Read>,
    /// A direct indexed draw: indices, first, base vertex.
    pub(super) indexed: Option<(u32, u32, i32)>,
    /// Its shaders pick buffers by an index they compute (not looked at).
    pub(super) picks: bool,
    pub(super) frame: u64,
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// A sampled draw is being prepared on this thread.
    static COLLECTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PICKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static READS: std::cell::RefCell<Vec<Read>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The list the last sample of this thread went to.
    static LAST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Draws this thread prepared, and of them not yet added to [`SEEN`].
    static MINE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// Draws prepared since the start, draws sampled in this second, and one in
/// how many is sampled.
#[cfg(feature = "diagnostics")]
static SEEN: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static TAKEN: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static STRIDE: AtomicU64 = AtomicU64::new(64);

/// Whether a sampled draw is being prepared on this thread: its reads are
/// gathered, and what a list made ready before is gone through again.
#[cfg(feature = "diagnostics")]
#[inline]
pub(crate) fn collecting() -> bool {
    COLLECTING.get()
}

/// A draw is about to be prepared: whether it is sampled (then its reads are
/// gathered until [`end`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn begin() -> bool {
    if !on() {
        return false;
    }
    LAST.set(0);
    // Counted per thread: lists are recorded on many threads at once.
    let (n, unsaid) = MINE.get();
    if unsaid >= 256 {
        SEEN.fetch_add(unsaid + 1, Ordering::Relaxed);
        MINE.set((n + 1, 0));
    } else {
        MINE.set((n + 1, unsaid + 1));
    }
    if n % STRIDE.load(Ordering::Relaxed).max(1) != 0
        || TAKEN.fetch_add(1, Ordering::Relaxed) >= draws_a_second()
    {
        return false;
    }
    COLLECTING.set(true);
    PICKS.set(false);
    READS.with_borrow_mut(Vec::clear);
    true
}

/// The sampled draw being prepared reads `[address, address + len)` of
/// `shadow`'s copy.
#[cfg(feature = "diagnostics")]
pub(crate) fn read(shadow: &std::sync::Arc<Shadow>, address: u64, len: u64, kind: Kind) {
    if !COLLECTING.get() || len == 0 {
        return;
    }
    READS.with_borrow_mut(|reads| {
        if reads.len() < 64
            && !reads.iter().any(|r| {
                std::sync::Arc::ptr_eq(&r.shadow, shadow) && r.address == address && r.len == len
            })
        {
            reads.push(Read {
                shadow: shadow.clone(),
                address,
                len,
                kind,
            });
        }
    });
}

/// The sampled draw being prepared reads a buffer view in a table.
#[cfg(feature = "diagnostics")]
pub(crate) fn view_read(
    shadow: &std::sync::Arc<Shadow>,
    address: u64,
    len: u64,
    view: &crate::descriptor::View,
) {
    if let Some((stride, raw, format, elements)) = crate::descriptor::host::view_shape(view) {
        read(
            shadow,
            address,
            len,
            Kind::View {
                stride,
                raw,
                format,
                elements,
            },
        );
    }
}

/// The sampled draw being prepared picks buffers by an index its shaders
/// compute.
#[cfg(feature = "diagnostics")]
pub(crate) fn picks() {
    if COLLECTING.get() {
        PICKS.set(true);
    }
}

/// The draw [`begin`] sampled is prepared (`ready`: it runs).
#[cfg(feature = "diagnostics")]
pub(crate) fn end(list: &HostList, ready: bool, pipeline: usize) {
    COLLECTING.set(false);
    let reads = READS.with_borrow_mut(std::mem::take);
    if !ready || reads.is_empty() && !PICKS.get() {
        return;
    }
    let name = crate::pipeline::host_pipeline(pipeline as crate::object::This).map_or_else(
        || format!("{pipeline:#x}"),
        |p| p.name.chars().take(240).collect(),
    );
    let sample = Sample {
        pipeline: name,
        reads,
        indexed: None,
        picks: PICKS.get(),
        frame: crate::frame::current(),
    };
    list.deferred().stale.push(sample);
    LAST.set(std::ptr::from_ref(list) as usize);
}

/// The indexed draw just prepared on `list`: its counts, for the sample if it
/// was one.
#[cfg(feature = "diagnostics")]
pub(crate) fn counts(list: &HostList, indices: u32, first: u32, base: i32) {
    if !on() || LAST.replace(0) != std::ptr::from_ref(list) as usize {
        return;
    }
    if let Some(sample) = list.deferred().stale.last_mut() {
        sample.indexed = Some((indices, first, base));
    }
}

/// The indirect draw just prepared on `list` reads its arguments in
/// `[address, address + len)` of `shadow`'s copy: for the sample if it was
/// one (`VICTORY_GEOMETRY_TRACE`; the detector does not look at arguments,
/// which shaders write).
#[cfg(feature = "diagnostics")]
pub(crate) fn arguments(list: &HostList, shadow: &std::sync::Arc<Shadow>, address: u64, len: u64) {
    if !on() || !super::geomtrace::on() || LAST.replace(0) != std::ptr::from_ref(list) as usize {
        return;
    }
    if let Some(sample) = list.deferred().stale.last_mut()
        && sample.reads.len() < 64
    {
        sample.reads.push(Read { shadow: shadow.clone(), address, len, kind: Kind::Arguments });
    }
}

/// What the line counts since it was last said.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Counts {
    draws: u64,
    picks: u64,
    reads: u64,
    on_cpu: u64,
    read_back: u64,
    bytes: u64,
    /// By content: (a), (b), (c).
    content: [u64; 3],
    /// By fate: (d), (e), told since.
    fate: [u64; 3],
    /// Index buffers checked, those with indices past the vertex views'
    /// elements; position views checked, those with wild elements.
    indexed: [u64; 2],
    positions: [u64; 2],
    /// Left out: over the budget, shaders write there, in place on the
    /// title's own pages, no element count known for an index check.
    budget: u64,
    written: u64,
    in_place: u64,
    examples: u32,
    examples_left_out: u64,
}

#[cfg(feature = "diagnostics")]
struct Line {
    counts: Counts,
    said: u64,
    /// The second the budgets are of: when it began, bytes compared in it,
    /// draws seen when it began.
    second: u64,
    second_bytes: u64,
    seen_at: u64,
    /// Turns of the windows of long reads.
    turn: usize,
    /// Draws seen when the line was last said.
    said_seen: u64,
}

#[cfg(feature = "diagnostics")]
static LINE: Mutex<Line> = Mutex::new(Line {
    counts: Counts {
        draws: 0,
        picks: 0,
        reads: 0,
        on_cpu: 0,
        read_back: 0,
        bytes: 0,
        content: [0; 3],
        fate: [0; 3],
        indexed: [0; 2],
        positions: [0; 2],
        budget: 0,
        written: 0,
        in_place: 0,
        examples: 0,
        examples_left_out: 0,
    },
    said: 0,
    second: 0,
    second_bytes: 0,
    seen_at: 0,
    turn: 0,
    said_seen: 0,
});

/// What a look knows of the read it compares, beside the bytes.
#[cfg(feature = "diagnostics")]
struct Context {
    shadow: std::sync::Arc<Shadow>,
    address: u64,
    len: u64,
    kind: Kind,
    /// The window compared.
    from: usize,
    to: usize,
    pipeline: String,
    frame: u64,
    indexed: Option<(u32, u32, i32)>,
    /// The fewest elements of the draw's vertex-fetch reads, if known.
    elements: Option<u64>,
    /// The asking the submission began at, and per 64 KiB page of the window
    /// the asking the copy took it at, as they were at the look.
    began: u64,
    taken: Vec<(usize, u64)>,
    /// How the bytes the card reads were read.
    how: &'static str,
}

/// A look at a copy in the card's memory, read back behind the submission.
#[cfg(feature = "diagnostics")]
struct Look {
    context: Context,
    /// Where its bytes are in the read-back buffer.
    at: usize,
    title: Vec<u8>,
    unmapped: Vec<bool>,
}

/// A list of ours and its read-back buffer.
#[cfg(feature = "diagnostics")]
struct Kit {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    buffer: ID3D12Resource,
    data: usize,
}

/// The looks a submission's read-back list holds, until it is sent.
#[cfg(feature = "diagnostics")]
pub(super) struct Looks {
    kit: Kit,
    looks: Vec<Look>,
}

#[cfg(feature = "diagnostics")]
struct Flight {
    value: u64,
    kit: Kit,
    looks: Vec<Look>,
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Air {
    fence: Option<ID3D12Fence>,
    value: u64,
    flights: std::collections::VecDeque<Flight>,
    spare: Vec<Kit>,
}

#[cfg(feature = "diagnostics")]
static AIR: Mutex<Option<Air>> = Mutex::new(None);

/// Reads title memory at `at` into `out`; per 4 KiB part, whether it is not
/// mapped (read as zeros).
#[cfg(feature = "diagnostics")]
fn read_title(at: usize, out: &mut [u8]) -> Vec<bool> {
    let n = out.len();
    let mut unmapped = vec![false; parts_of(at, n)];
    if crate::host::read_into(at as *const u8, out) {
        return unmapped;
    }
    let (mut a, mut k) = (0, 0);
    while a < n {
        let b = (((at + a) / PART + 1) * PART - at).min(n);
        if !crate::host::read_into((at + a) as *const u8, &mut out[a..b]) {
            out[a..b].fill(0);
            unmapped[k] = true;
        }
        a = b;
        k += 1;
    }
    unmapped
}

/// A submission is prepared (its refreshes run, its sends taken; its lists
/// not sent yet): the looks finished since are judged, and its sampled
/// draws' reads looked at. What is to be read back from the card goes in a
/// list of ours, for [`send`] to put behind the submission's lists. `began`:
/// the last asking of the write watch when its preparing began.
#[cfg(feature = "diagnostics")]
pub(super) fn prepared(host: &Host, runs: &[&HostList], began: u64) -> Option<Looks> {
    landed();
    // `VICTORY_GEOMETRY_TRACE` looks at the samples first, where they are.
    if super::geomtrace::on() {
        super::geomtrace::prepared(runs);
    }
    let mut samples: Vec<Sample> = Vec::new();
    for list in runs {
        samples.append(&mut list.deferred().stale);
    }
    let now = now_ms();
    let mut line = LINE.lock().unwrap_or_else(|e| e.into_inner());
    // The budgets are per second; one draw in how many is sampled follows
    // the draws of the second before.
    if now >= line.second + 1000 {
        let seen = SEEN.load(Ordering::Relaxed);
        let last = seen.saturating_sub(line.seen_at);
        let secs = (now - line.second).max(1000) as f64 / 1000.0;
        let stride = if line.second == 0 {
            64
        } else {
            ((last as f64 / secs) as u64 / draws_a_second()).max(1)
        };
        STRIDE.store(stride, Ordering::Relaxed);
        TAKEN.store(0, Ordering::Relaxed);
        (line.second, line.second_bytes, line.seen_at) = (now, 0, seen);
    }
    if line.said == 0 {
        line.said = now;
    }
    if now >= line.said + LINE_MS && compares() {
        say(&mut line, now);
    }
    // (Sampled for `VICTORY_GEOMETRY_TRACE` alone: nothing is compared.)
    if samples.is_empty() || !compares() {
        return None;
    }
    // What shaders of this submission write, and what title buffer copies
    // done on the card in its lists put into host copies (title memory has
    // those bytes already, the copy not until the list runs): left out.
    let mut written: Vec<(u64, usize, usize)> = Vec::new();
    for list in runs {
        for step in &list.deferred().copies {
            match step {
                Step::GpuWrite(shadow, at, len) => written.push((shadow.id(), *at, *at + *len)),
                Step::Placed(placed) => {
                    written.push((placed.shadow.id(), placed.dst, placed.dst + placed.len))
                }
                _ => {}
            }
        }
    }
    let mut looks: Vec<Look> = Vec::new();
    let mut back_bytes = 0usize;
    for sample in samples {
        line.counts.draws += 1;
        if sample.picks {
            line.counts.picks += 1;
        }
        // The elements the draw's vertices can be fetched from: none known if
        // it also reads raw or structured views (vertices may come from
        // those), else the most of its typed views. The fewest was taken
        // before, and a small typed table beside the vertex streams made every
        // index look past them (runs of 2026-11-30 20:53: one index buffer of
        // 168 indices up to 62, four pipelines, "past the 8 elements", title
        // memory's own indices the same).
        let untyped = sample.reads.iter().any(|r| matches!(r.kind, Kind::View { raw: true, .. } | Kind::View { stride: 1.., .. }));
        let elements = if untyped { None } else { sample.reads.iter().filter_map(|r| r.kind.elements(r.len)).max() };
        for r in sample.reads.iter().filter(|r| r.kind != Kind::Arguments) {
            let shadow = &r.shadow;
            let (start, end) = shadow.title_range();
            let (mut from, mut to) = (
                (r.address as usize).max(start),
                ((r.address + r.len) as usize).min(end),
            );
            // A direct indexed draw: the indices it reads.
            if let (Kind::Index { format }, Some((indices, first, _))) = (r.kind, sample.indexed) {
                let size = if format == INDEX_32 { 4 } else { 2 };
                from = (r.address as usize + first as usize * size).clamp(from, to);
                to = (from + indices as usize * size).min(to);
            }
            if from >= to {
                continue;
            }
            line.turn = line.turn.wrapping_add(1);
            let (from, to) = window(from, to - from, line.turn);
            if line.second_bytes + (to - from) as u64 > BYTES_A_SECOND {
                line.counts.budget += 1;
                continue;
            }
            let id = shadow.id();
            if shadow.writes_pending_in(from, to)
                || shadow.card_kept_in(from, to)
                || written.iter().any(|w| w.0 == id && w.1 < to && from < w.2)
            {
                line.counts.written += 1;
                continue;
            }
            let taken: Vec<(usize, u64)> = (from / PAGE..to.div_ceil(PAGE))
                .map(|p| (p * PAGE, shadow.taken_at((p * PAGE).max(from))))
                .collect();
            let context = |how| Context {
                shadow: shadow.clone(),
                address: r.address,
                len: r.len,
                kind: r.kind,
                from,
                to,
                pipeline: sample.pipeline.clone(),
                frame: sample.frame,
                indexed: sample.indexed,
                elements,
                began,
                taken: taken.clone(),
                how,
            };
            let n = to - from;
            // What the card reads, read on the CPU where it can be.
            let held: Option<(Vec<u8>, &'static str)> = if shadow.in_place() {
                match crate::port::our_view_of(from as u64, n as u64) {
                    Some(view) if crate::port::wanted(start as u64, (end - start) as u64) => {
                        let mut held = vec![0u8; n];
                        crate::host::read_into(view as *const u8, &mut held)
                            .then_some((held, "our view of the section (renderer port 1)"))
                    }
                    _ => None,
                }
                .or_else(|| {
                    line.counts.in_place += 1;
                    None
                })
            } else if let Some(bytes) = shadow.pc_bytes() {
                // SAFETY: inside the copy's mapping (the window lies in its
                // title range); the submission lock is held, and what lands
                // meanwhile is read as it is.
                let held =
                    unsafe { std::slice::from_raw_parts(bytes.add(from - start), n) }.to_vec();
                Some((held, "the copy's bytes in the PC's memory"))
            } else {
                // Read back from the card behind the submission.
                if back_bytes + n > MOST_READ_BACK {
                    line.counts.budget += 1;
                    continue;
                }
                let mut title = vec![0u8; n];
                let unmapped = read_title(from, &mut title);
                line.second_bytes += n as u64;
                looks.push(Look {
                    context: context("read back from the card behind the submission"),
                    at: back_bytes,
                    title,
                    unmapped,
                });
                back_bytes += n.next_multiple_of(16);
                continue;
            };
            let Some((held, how)) = held else {
                continue;
            };
            let mut title = vec![0u8; n];
            let unmapped = read_title(from, &mut title);
            line.second_bytes += n as u64;
            line.counts.on_cpu += 1;
            judge(&mut line, &context(how), &title, &held, &unmapped);
        }
    }
    drop(line);
    if looks.is_empty() {
        return None;
    }
    record(host, looks)
}

/// The read-back list for `looks`.
#[cfg(feature = "diagnostics")]
fn record(host: &Host, mut looks: Vec<Look>) -> Option<Looks> {
    let mut held = AIR.lock().unwrap_or_else(|e| e.into_inner());
    let air = held.get_or_insert_with(Air::default);
    if air.flights.len() >= 8 {
        drop(held);
        LINE.lock().unwrap_or_else(|e| e.into_inner()).counts.budget += looks.len() as u64;
        return None;
    }
    let kit = match air.spare.pop() {
        Some(kit) => kit,
        None => {
            let (allocator, list) = host.make_prelude()?;
            let (buffer, data) = host.shared_buffer(MOST_READ_BACK as u64)?;
            name(&buffer, || {
                "stale draws: bytes read back from copies on the card (VICTORY_STALE_DRAWS)".into()
            });
            Kit {
                allocator,
                list,
                buffer,
                data: data as usize,
            }
        }
    };
    // SAFETY: our own allocator and list, not in use (spare or new); live
    // buffers, the ranges inside them (checked against their width).
    let recorded = unsafe {
        (|| -> windows::core::Result<()> {
            kit.allocator.Reset()?;
            kit.list.Reset(&kit.allocator, None)?;
            looks.retain(|look| {
                let c = &look.context;
                let source = &c.shadow.buffer;
                let offset = c.shadow.gpu(c.from as u64) - source.GetGPUVirtualAddress();
                let n = (c.to - c.from) as u64;
                if offset + n > c.shadow.width() {
                    return false;
                }
                kit.list
                    .CopyBufferRegion(&kit.buffer, look.at as u64, source, offset, n);
                true
            });
            kit.list.Close()
        })()
    };
    if recorded.is_err() || looks.is_empty() {
        air.spare.push(kit);
        return None;
    }
    Some(Looks { kit, looks })
}

/// Sends the read-back list of [`prepared`] right behind the submission's
/// lists, before its signal.
#[cfg(feature = "diagnostics")]
pub(super) fn send(host: &Host, looks: Looks) {
    let mut air = AIR.lock().unwrap_or_else(|e| e.into_inner());
    let air = air.get_or_insert_with(Air::default);
    if air.fence.is_none() {
        // SAFETY: plain object creation.
        air.fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok();
    }
    let Some(fence) = air.fence.clone() else {
        air.spare.push(looks.kit);
        return;
    };
    air.value += 1;
    let value = air.value;
    let Ok(list) = looks.kit.list.cast::<ID3D12CommandList>() else {
        air.spare.push(looks.kit);
        return;
    };
    // SAFETY: a closed list of ours; the fence is ours.
    let sent = unsafe {
        host.queue.ExecuteCommandLists(&[Some(list)]);
        host.queue.Signal(&fence, value)
    };
    if sent.is_err() {
        // (Its looks are never judged; the kit is let go.)
        return;
    }
    air.flights.push_back(Flight {
        value,
        kit: looks.kit,
        looks: looks.looks,
    });
}

/// The looks whose read-back has run are judged.
#[cfg(feature = "diagnostics")]
fn landed() {
    let done: Vec<Flight> = {
        let mut air = AIR.lock().unwrap_or_else(|e| e.into_inner());
        let Some(air) = air.as_mut() else {
            return;
        };
        let Some(fence) = &air.fence else {
            return;
        };
        // SAFETY: a plain query.
        let reached = unsafe { fence.GetCompletedValue() };
        let mut done = Vec::new();
        while air.flights.front().is_some_and(|f| f.value <= reached) {
            done.extend(air.flights.pop_front());
        }
        done
    };
    if done.is_empty() {
        return;
    }
    let mut line = LINE.lock().unwrap_or_else(|e| e.into_inner());
    let mut spare = Vec::new();
    for flight in done {
        for look in &flight.looks {
            let n = look.context.to - look.context.from;
            // SAFETY: the read-back has run; the bytes lie inside the buffer.
            let held =
                unsafe { std::slice::from_raw_parts((flight.kit.data + look.at) as *const u8, n) };
            line.counts.read_back += 1;
            judge(&mut line, &look.context, &look.title, held, &look.unmapped);
        }
        spare.push(flight.kit);
    }
    drop(line);
    let mut air = AIR.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(air) = air.as_mut() {
        air.spare.extend(spare);
    }
}

/// Counts what a look found, and says it as an example while there is room.
#[cfg(feature = "diagnostics")]
fn judge(line: &mut Line, c: &Context, title: &[u8], held: &[u8], unmapped: &[bool]) {
    let n = c.to - c.from;
    line.counts.reads += 1;
    line.counts.bytes += n as u64;
    let diff = compare(c.from, title, held, unmapped);
    // Index buffers: indices past what the vertex views hold.
    let mut notes = Vec::new();
    if let Kind::Index { format } = c.kind
        && let Some(elements) = c.elements
        && let Some((_, _, base)) = c.indexed
    {
        if let Some((count, past, most)) = indices_past(held, format, base, elements) {
            line.counts.indexed[0] += 1;
            if past > 0 {
                line.counts.indexed[1] += 1;
                let title_past = indices_past(title, format, base, elements).map_or(0, |t| t.1);
                notes.push(format!(
                    "{past} of {count} indices the card reads (base vertex {base}) are past the {elements} elements of the draw's typed \
                     vertex views (the largest {most}; of title memory's indices {title_past})"
                ));
            }
        }
    }
    // Typed three-float views: positions far off the rest of their buffer.
    if let Kind::View {
        stride: 0,
        raw: false,
        format: FLOAT3,
        ..
    } = c.kind
    {
        let skip = (c.from - c.address as usize) % 12;
        let (wild, looked) = wild_positions(&title[skip.min(n)..], &held[skip.min(n)..], 12);
        if looked > 0 {
            line.counts.positions[0] += 1;
            if wild > 0 {
                line.counts.positions[1] += 1;
                notes.push(format!("{wild} of {looked} positions the card reads lie far off the box of title memory's"));
            }
        }
    }
    let content = diff.content();
    if content == Content::Same && notes.is_empty() {
        return;
    }
    // What becomes of it: per page that differs, the worst.
    let in_place = c.shadow.in_place();
    let whole = c.shadow.copied_whole();
    let mut worst: Option<Fate> = None;
    for &page in diff.pages.iter().take(8) {
        let taken = c.taken.iter().find(|t| t.0 == page).map_or(0, |t| t.1);
        let (lo, hi) = (page.max(c.from), (page + PAGE).min(c.to));
        let told = !in_place
            && crate::watch::writes(lo, hi, true).is_some_and(|(_, notes)| {
                notes.iter().any(|&(p, w)| p == page / PAGE && w > taken)
            });
        let f = fate(in_place, whole, taken, c.began, told);
        worst = Some(worst.map_or(f, |w| w.worse(f)));
    }
    match content {
        Content::Zeros => line.counts.content[0] += 1,
        Content::Other => line.counts.content[1] += 1,
        Content::Unmapped => line.counts.content[2] += 1,
        Content::Same => {}
    }
    match worst.map(Fate::letter) {
        Some("d") => line.counts.fate[0] += 1,
        Some("e") => line.counts.fate[1] += 1,
        Some(_) => line.counts.fate[2] += 1,
        None => {}
    }
    // Examples: not of what the next refresh takes anyway. Indices past the
    // vertex views or wild positions are named even when the bytes are title
    // memory's (run of 2026-11-30 20:21: one such index buffer was only
    // counted, so the draw it went with, perhaps the stretched boat, was not
    // known).
    if worst == Some(Fate::Told) || (content == Content::Same && notes.is_empty()) {
        return;
    }
    if line.counts.examples >= EXAMPLES {
        line.counts.examples_left_out += 1;
        return;
    }
    line.counts.examples += 1;
    let first = diff.first.map(|k| c.from + k);
    let bytes_at = |b: &[u8]| {
        diff.first
            .map(|k| format!("{:02x?}", &b[k..(k + 16).min(b.len())]))
            .unwrap_or_default()
    };
    let taken_text: Vec<String> = c
        .taken
        .iter()
        .map(|(p, t)| format!("{p:#x}: {t}"))
        .collect();
    tracing::warn!(
        "stale draws: pipeline {} (frame {}, {} frames ago) reads {} at {:#x}+{:#x}; compared {:#x}..{:#x} ({}): {} {}; {} bytes differ in {} of {} \
         4 KiB parts ({} where the card reads zeros), from {} to {:#x}{}; title pages not mapped there {} bytes; {}; the submission began at \
         asking {}, the copy took its pages at [{}]; {}{}{}",
        c.pipeline,
        c.frame,
        crate::frame::current().saturating_sub(c.frame),
        c.kind.text(),
        c.address,
        c.len,
        c.from,
        c.to,
        c.how,
        match content {
            Content::Zeros => "(a) the card reads zeros where title memory has data",
            Content::Other => "(b) the card reads other bytes than title memory's",
            Content::Unmapped => "(c) title memory's pages are not mapped where the draw reads",
            Content::Same => "the bytes are title memory's",
        },
        match worst {
            Some(Fate::TakenNow) =>
                "(d) the copy took the page in this submission and still differs",
            Some(Fate::Whole) =>
                "(d) the memory is not watched and this submission copied it whole, still differs",
            Some(Fate::InPlace) => "(e) in place: nothing takes it",
            Some(Fate::Never) =>
                "(e) not taken in this submission, and the watch knows of no write since: nothing will bring it up to date",
            Some(Fate::Told) => "told since",
            None => "",
        },
        diff.bytes,
        diff.zero_parts + diff.other_parts,
        diff.parts,
        diff.zero_parts,
        first.map_or_else(|| "-".to_owned(), |f| format!("{f:#x}")),
        c.from + diff.last,
        if first.is_some() {
            format!(
                " (the card {}, title memory {})",
                bytes_at(held),
                bytes_at(title)
            )
        } else {
            String::new()
        },
        diff.unmapped,
        c.shadow.story(),
        c.began,
        taken_text.join(", "),
        first.map_or_else(String::new, crate::watch::block_story),
        if notes.is_empty() {
            String::new()
        } else {
            format!("; {}", notes.join("; "))
        },
        if c.shadow.written() {
            "; shaders were declared to write this copy"
        } else {
            ""
        },
    );
}

/// The line of the last period, and the counts begun again.
#[cfg(feature = "diagnostics")]
fn say(line: &mut Line, now: u64) {
    let c = std::mem::take(&mut line.counts);
    let secs = (now - line.said).max(1) as f64 / 1000.0;
    line.said = now;
    let seen = SEEN.load(Ordering::Relaxed);
    let rate = (seen.saturating_sub(line.said_seen) as f64 / secs) as u64;
    line.said_seen = seen;
    let in_air = AIR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or(0, |a| a.flights.len());
    tracing::info!(
        "stale draws (VICTORY_STALE_DRAWS=1) in {secs:.1} s: {} draws sampled (one in {} of {} prepared a second), {} buffers compared ({} on the CPU, \
         {} read back from the card), {:.2} MB compared; mismatches: (a) zeros where title memory has data {}, (b) other bytes {}, (c) title \
         pages not mapped where the draw reads {}; of them (d) taken in this submission and still not title memory's {}, (e) not taken and no \
         write known since: never brought up to date {}, told since (the next refresh takes it) {}; index buffers with indices past the vertex \
         views' elements {} of {}; position views far off the rest of their buffer {} of {}; left out: {} over the budget, {} written by \
         shaders or copies on the card, {} in place on the title's own pages, {} draws pick buffers by index (not compared); {} examples not said; {} read-backs in the air",
        c.draws,
        STRIDE.load(Ordering::Relaxed),
        rate,
        c.reads,
        c.on_cpu,
        c.read_back,
        c.bytes as f64 / 1e6,
        c.content[0],
        c.content[1],
        c.content[2],
        c.fate[0],
        c.fate[1],
        c.fate[2],
        c.indexed[1],
        c.indexed[0],
        c.positions[1],
        c.positions[0],
        c.budget,
        c.written,
        c.in_place,
        c.picks,
        c.examples_left_out,
        in_air,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(at: usize, n: usize) -> Vec<bool> {
        vec![false; parts_of(at, n)]
    }

    #[test]
    fn the_same_bytes_are_no_mismatch() {
        let title: Vec<u8> = (0..10_000u32).map(|i| i as u8).collect();
        let d = compare(0x1000_0100, &title, &title, &none(0x1000_0100, title.len()));
        assert_eq!(d.content(), Content::Same);
        assert_eq!(
            (d.bytes, d.first, d.zero_parts, d.other_parts),
            (0, None, 0, 0)
        );
        // 0x100..0x2810 from a part's start: three parts.
        assert_eq!(d.parts, 3);
    }

    #[test]
    fn zeros_where_title_memory_has_data_are_class_a() {
        let at = 0x2000_0000;
        let title = vec![7u8; 3 * PART];
        let mut held = title.clone();
        held[PART..2 * PART].fill(0);
        let d = compare(at, &title, &held, &none(at, title.len()));
        assert_eq!(d.content(), Content::Zeros);
        assert_eq!((d.zero_parts, d.other_parts, d.bytes), (1, 0, PART as u64));
        assert_eq!((d.first, d.last), (Some(PART), 2 * PART));
        assert_eq!(d.pages, vec![at]);
    }

    #[test]
    fn a_part_only_partly_zero_is_other_bytes() {
        let at = 0x3000_0000;
        let title = vec![1u8; PART];
        let mut held = title.clone();
        held[..16].fill(0);
        held[100] = 9;
        let d = compare(at, &title, &held, &none(at, PART));
        assert_eq!(d.content(), Content::Other);
        assert_eq!((d.zero_parts, d.other_parts, d.bytes), (0, 1, 17));
        assert_eq!((d.first, d.last), (Some(0), 101));
    }

    #[test]
    fn zeros_over_zeros_are_no_mismatch() {
        let at = 0x3000_0000;
        let d = compare(at, &[0u8; 64], &[0u8; 64], &none(at, 64));
        assert_eq!(d.content(), Content::Same);
    }

    #[test]
    fn unmapped_parts_are_not_compared_and_are_class_c() {
        let at = 0x4000_0800;
        let title = vec![0u8; 2 * PART];
        let held = vec![5u8; 2 * PART];
        // Parts: 0x4000_0000 (half), 0x4000_1000, 0x4000_2000 (half).
        let mut unmapped = none(at, title.len());
        assert_eq!(unmapped.len(), 3);
        unmapped.fill(true);
        let d = compare(at, &title, &held, &unmapped);
        assert_eq!(d.content(), Content::Unmapped);
        assert_eq!((d.parts, d.unmapped, d.bytes), (0, 2 * PART as u64, 0));
        // With the middle part mapped it is compared, and the difference wins.
        unmapped[1] = false;
        let d = compare(at, &title, &held, &unmapped);
        assert_eq!(d.content(), Content::Other);
        assert_eq!(
            (d.parts, d.unmapped, d.bytes),
            (1, PART as u64, PART as u64)
        );
        assert_eq!(d.first, Some(PART / 2));
    }

    #[test]
    fn zeros_win_over_other_differences() {
        let at = 0;
        let title = vec![3u8; 2 * PART];
        let mut held = vec![4u8; 2 * PART];
        held[PART..].fill(0);
        let d = compare(at, &title, &held, &none(at, title.len()));
        assert_eq!(d.content(), Content::Zeros);
        assert_eq!((d.zero_parts, d.other_parts), (1, 1));
    }

    #[test]
    fn differing_pages_are_named_once_each() {
        let at = PAGE - PART;
        let title = vec![1u8; 3 * PART];
        let held = vec![2u8; 3 * PART];
        let d = compare(at, &title, &held, &none(at, title.len()));
        assert_eq!(d.pages, vec![0, PAGE]);
    }

    #[test]
    fn what_becomes_of_a_mismatch() {
        // Taken after the submission began, nothing told: (d).
        assert_eq!(fate(false, false, 11, 10, false), Fate::TakenNow);
        // Taken before it, nothing told: (e), never fixed.
        assert_eq!(fate(false, false, 10, 10, false), Fate::Never);
        assert_eq!(fate(false, false, 0, 10, false), Fate::Never);
        // A write known since it was taken: the next refresh takes it.
        assert_eq!(fate(false, false, 3, 10, true), Fate::Told);
        assert_eq!(fate(false, false, 11, 10, true), Fate::Told);
        // Not watched: copied whole now, still differs.
        assert_eq!(fate(false, true, 0, 10, false), Fate::Whole);
        // In place: nothing takes it, whatever the numbers.
        assert_eq!(fate(true, false, 11, 10, true), Fate::InPlace);
        assert_eq!(Fate::TakenNow.letter(), "d");
        assert_eq!(Fate::Whole.letter(), "d");
        assert_eq!(Fate::Never.letter(), "e");
        assert_eq!(Fate::InPlace.letter(), "e");
        assert_eq!(Fate::Told.letter(), "told");
    }

    #[test]
    fn the_worst_fate_is_told_of() {
        assert_eq!(Fate::Told.worse(Fate::TakenNow), Fate::TakenNow);
        assert_eq!(Fate::TakenNow.worse(Fate::Told), Fate::TakenNow);
        assert_eq!(Fate::TakenNow.worse(Fate::Never), Fate::Never);
        assert_eq!(Fate::Never.worse(Fate::Whole), Fate::Never);
        assert_eq!(Fate::Whole.worse(Fate::InPlace), Fate::InPlace);
    }

    #[test]
    fn indices_past_the_vertices() {
        let mut bytes = Vec::new();
        for i in [0u16, 5, 9, u16::MAX, 10, 3] {
            bytes.extend_from_slice(&i.to_le_bytes());
        }
        // Ten vertices: 10 is past; the cut value is not an index.
        assert_eq!(indices_past(&bytes, INDEX_16, 0, 10), Some((5, 1, 10)));
        // A base vertex moves them all.
        assert_eq!(indices_past(&bytes, INDEX_16, 1, 10), Some((5, 2, 11)));
        assert_eq!(indices_past(&bytes, INDEX_16, -1, 10), Some((5, 1, 9)));
        let mut wide = Vec::new();
        for i in [7u32, 70_000, u32::MAX] {
            wide.extend_from_slice(&i.to_le_bytes());
        }
        assert_eq!(
            indices_past(&wide, INDEX_32, 0, 65_536),
            Some((2, 1, 70_000))
        );
        assert_eq!(indices_past(&wide, 1, 0, 10), None);
    }

    fn floats(points: &[[f32; 3]]) -> Vec<u8> {
        points
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect()
    }

    #[test]
    fn positions_far_off_their_box() {
        let title = floats(&[
            [0.0, 0.0, 0.0],
            [1.0, 2.0, 3.0],
            [-1.0, 0.5, 2.0],
            [0.5, 0.5, 0.5],
        ]);
        assert_eq!(wild_positions(&title, &title, 12), (0, 4));
        let held = floats(&[
            [0.0, 0.0, 0.0],
            [1.0, 2.0, 3.0],
            [1e6, 0.5, 2.0],
            [f32::NAN, 0.5, 0.5],
        ]);
        assert_eq!(wild_positions(&title, &held, 12), (2, 4));
        // Near the box is not wild.
        let held = floats(&[
            [0.0, 0.0, 0.0],
            [5.0, 2.0, 3.0],
            [-1.0, 0.5, 2.0],
            [0.5, 0.5, 0.5],
        ]);
        assert_eq!(wild_positions(&title, &held, 12), (0, 4));
        // No box from title memory: nothing said.
        let nothing = floats(&[[f32::NAN, 0.0, 0.0]]);
        assert_eq!(wild_positions(&nothing, &nothing, 12), (0, 0));
    }

    #[test]
    fn long_reads_are_compared_by_windows_in_turn() {
        assert_eq!(window(0x1000, 0x100, 7), (0x1000, 0x1100));
        let len = 3 * MOST_A_READ + 10;
        let a = 0x10_0000 + 8;
        assert_eq!(window(a, len, 0), (a, a + MOST_A_READ));
        let (f, t) = window(a, len, 1);
        assert_eq!((f % PART, t - f), (0, MOST_A_READ));
        // The last window ends with the read.
        let (f, t) = window(a, len, 3);
        assert_eq!(t, a + len);
        assert!(f < t && f.is_multiple_of(PART));
        assert_eq!(window(a, len, 4), window(a, len, 0));
    }

    #[test]
    fn parts_of_a_range() {
        assert_eq!(parts_of(0, 0), 0);
        assert_eq!(parts_of(0, 1), 1);
        assert_eq!(parts_of(PART - 1, 2), 2);
        assert_eq!(parts_of(PART, PART), 1);
    }
}
