//! Diagnostics (`VICTORY_GEOMETRY_TRACE`, diagnostics builds; off by
//! default): the data of suspect draws, by buffer. Why: expanding, stretched
//! geometry around the boats in RC2 and RC3 (the owner, 2026-12-02), and no
//! line that says which buffers such draws read or who wrote them last.
//!
//! A host copy of a title buffer ([`Shadow`]) gets its bytes from four
//! sides, and the trace notes each where it happens:
//!
//! - a shader of a submission was declared to write it (`Shadow::writing`,
//!   at the submission; `Shadow::gpu_writes` notes the list when the write
//!   is recorded);
//! - what a shader wrote was put into title memory (`Shadow::land_back`);
//! - a refresh took title memory into it (`Shadow::update`): pages the
//!   title wrote since, pages never taken, or all of it where the memory is
//!   not watched;
//! - the title's pages under it were mapped anew
//!   (`crate::watch::title_memory_remapped`).
//!
//! The draws are the ones [`staledraws`] samples (the same samples: the
//! detector need not be on), with their vertex and index buffers, the
//! buffer views their shaders read and, for an indirect draw, its
//! arguments. When their submission is prepared ([`prepared`]: its
//! refreshes run, its lists not sent yet) a draw is suspect for a buffer
//! that was written, refreshed or remapped in the [`recent`] frames before
//! it, and per buffer the trace counts
//!
//! what follows, in two classes. Proven by what was counted:
//!
//! - direct indexed draws whose first index and count reach past the index
//!   buffer (their own numbers);
//! - direct indexed draws whose indices, read on the CPU (the copy's bytes
//!   in the PC's memory, else title memory's), are at or past the elements
//!   of the draw's typed vertex views. The bytes are read with no lock on
//!   them, while other threads may write them: one look can see a buffer
//!   half written, so a single count is weak and a steady one is not.
//!
//! Possible, which the trace cannot tell from the harmless case:
//!
//! - refreshes whose range, looked at after the take, overlaps bytes the
//!   card keeps of a shader (`VICTORY_WC_NO_BACK`) or a range a submission
//!   in flight writes. `Shadow::update` refreshes around both, so a count
//!   means a write was declared while the refresh ran; whether its bytes
//!   were replaced is not known;
//! - refreshes into a copy the view heap shows unordered views of that no
//!   shader was ever declared to write (a view a shader picks by index is
//!   declared by nobody, `crate::picked`). Every such refresh is counted,
//!   whether or not a shader stored there: it says where an undeclared
//!   store would have been lost, not that one was;
//! - suspect draws sent while a list that had recorded a shader write to
//!   the buffer was not sent yet. The draw runs before that write, which is
//!   also what happens when the title records lists side by side and sends
//!   them in its own order.
//!
//! Said and not ranked: suspect draws that read a range a submission in
//! flight writes (it runs first on the card).
//!
//! What the trace cannot tell at all: which bytes of a page the title wrote
//! ("a refresh of pages the title wrote" is by page, or by 64 KiB block of
//! guarded memory); what a shader stored through a view nobody declared;
//! and, for copies in place and ranges the card keeps, when the write was
//! sent (it is noted when it is recorded).
//!
//! Every [`LINE_MS`] a line says the sums, and the buffers are said one a
//! line, those with proven events first, then those with possible ones: who
//! wrote each last and how many frames ago, its generation (how often the
//! writer or the frame of the last change changed), and its counts.
//!
//! `VICTORY_GEOMETRY_TRACE=1` also looks at indirect arguments again where
//! they run (`crate::indirect::check`, counted in the frame line), which
//! puts a wait before such executions; `=2` leaves that out. With the
//! switch unset nothing of this runs: the hooks ask one flag, in
//! diagnostics builds only.

use super::staledraws::{INDEX_32, Kind, indices_past};
use super::*;
use crate::shadow::Shadow;

/// How often the lines come, in milliseconds.
const LINE_MS: u64 = 5000;
/// Buffers said a period, at most.
const SAID: usize = 12;
/// Index bytes read on the CPU a second, at most, and of one draw.
const INDEX_BYTES_A_SECOND: u64 = 2 << 20;
const INDEX_BYTES_A_DRAW: usize = 64 << 10;
/// Lists with a recorded write not sent yet kept per buffer, at most, and
/// for how many frames (a list reset without being sent).
const UNSENT: usize = 8;
const UNSENT_FRAMES: u64 = 600;

/// What `VICTORY_GEOMETRY_TRACE` says: 0 off, 1 everything, 2 the buffers
/// without the looks at indirect arguments.
fn parse(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        None | Some("" | "0") => 0,
        Some("2") => 2,
        Some(_) => 1,
    }
}

fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse(std::env::var("VICTORY_GEOMETRY_TRACE").ok().as_deref());
        if mode > 0 {
            tracing::info!(
                draws_a_second = draws_a_second(),
                frames = recent(),
                argument_checks = mode == 1,
                "geometry trace (VICTORY_GEOMETRY_TRACE): the buffers of sampled draws that were written, refreshed or remapped shortly before are said by buffer"
            );
        }
        mode
    })
}

/// Whether the trace is on.
#[inline]
pub(crate) fn on() -> bool {
    mode() > 0
}

/// Whether clamped indirect arguments are looked at again where they run
/// (`crate::indirect::check`).
#[inline]
pub(crate) fn checks() -> bool {
    mode() == 1
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
}

/// Draws sampled a second for the trace, at most
/// (`VICTORY_GEOMETRY_TRACE_DRAWS`).
pub(crate) fn draws_a_second() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| number("VICTORY_GEOMETRY_TRACE_DRAWS", 1000).clamp(1, 100_000))
}

/// How many frames after a write, refresh or remap of a buffer a draw that
/// reads it is suspect (`VICTORY_GEOMETRY_TRACE_FRAMES`).
fn recent() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| number("VICTORY_GEOMETRY_TRACE_FRAMES", 8))
}

/// Who changed a copy's bytes last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Writer {
    /// Nobody since the trace began.
    #[default]
    Nobody,
    /// A shader of a submission that was declared to write it.
    Shader,
    /// A shader was recorded to write it in place (title memory itself):
    /// nothing is declared or sent, so this is when it was recorded.
    InPlace,
    /// A shader was recorded to write a range the card keeps
    /// (`VICTORY_WC_NO_BACK`): as [`Writer::InPlace`].
    CardKept,
    /// What a shader wrote was put into title memory.
    Landed,
    /// A refresh took pages the title wrote since they were taken.
    Title,
    /// A refresh took pages never taken before.
    First,
    /// A refresh took the range whole (the memory is not watched).
    Whole,
    /// The title's pages under it were mapped anew.
    Remap,
}

impl Writer {
    fn text(self) -> &'static str {
        match self {
            Writer::Nobody => "nobody since the trace began",
            Writer::Shader => "a shader declared to write it (its submission was sent)",
            Writer::InPlace => "a shader recorded to write it in place (when it ran is not known)",
            Writer::CardKept => "a shader recorded to write a range the card keeps (when it ran is not known)",
            Writer::Landed => "a shader's write put into title memory",
            Writer::Title => "a refresh of pages the title wrote in (by page or block: which bytes is not known)",
            Writer::First => "a refresh of pages never taken before",
            Writer::Whole => "a refresh of the whole range (memory not watched)",
            Writer::Remap => "a remap of the title's pages under it",
        }
    }

    /// Which of [`Buffer::last`] it is noted in.
    fn slot(self) -> Option<usize> {
        match self {
            Writer::Nobody => None,
            Writer::Shader | Writer::InPlace | Writer::CardKept => Some(0),
            Writer::Landed => Some(1),
            Writer::Title | Writer::First | Writer::Whole => Some(2),
            Writer::Remap => Some(3),
        }
    }
}

/// What is counted of a buffer, or of all, in a period.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// Sampled draws that read it, and of them those within [`recent`]
    /// frames of a change.
    pub(crate) draws: u64,
    pub(crate) suspect: u64,
    /// Those reads by kind: vertex buffer, index buffer, buffer view, root
    /// view, indirect arguments.
    pub(crate) kinds: [u64; 5],
    /// Ranges shaders of submissions were declared to write, landings,
    /// refreshes that took bytes, the bytes, of them first takes, remaps.
    pub(crate) shader_writes: u64,
    /// Shader writes recorded in place or into ranges the card keeps.
    pub(crate) direct_writes: u64,
    pub(crate) landings: u64,
    pub(crate) refreshes: u64,
    pub(crate) refreshed: u64,
    pub(crate) first_takes: u64,
    pub(crate) remaps: u64,
    /// Refreshes whose range, after the take, overlaps bytes the card keeps
    /// of a shader or a range a submission in flight writes, and refreshes
    /// into a copy with unordered views that no shader was declared to
    /// write.
    pub(crate) over_kept: u64,
    pub(crate) over_pending: u64,
    pub(crate) over_shown: u64,
    /// Suspect draws sent while a list that had recorded a write to it was
    /// not sent yet, and those that read a range a submission in flight
    /// writes.
    pub(crate) early: u64,
    pub(crate) in_flight: u64,
    /// Direct indexed draws whose indices were read, of them from title
    /// memory, those with indices at or past the vertex views' elements,
    /// and those whose first index and count reach past the index buffer.
    pub(crate) indexed: u64,
    pub(crate) indexed_title: u64,
    pub(crate) indices_past: u64,
    pub(crate) counts_past: u64,
}

impl Counts {
    /// Events that are faults by what was counted: draws past their index
    /// buffer, and indices past the vertices.
    pub(crate) fn proven(&self) -> u64 {
        self.indices_past + self.counts_past
    }

    /// Events the trace cannot tell from the harmless case.
    pub(crate) fn possible(&self) -> u64 {
        self.over_kept + self.over_pending + self.over_shown + self.early
    }

    fn add(&mut self, other: &Counts) {
        self.draws += other.draws;
        self.suspect += other.suspect;
        for (a, b) in self.kinds.iter_mut().zip(other.kinds) {
            *a += b;
        }
        self.shader_writes += other.shader_writes;
        self.direct_writes += other.direct_writes;
        self.landings += other.landings;
        self.refreshes += other.refreshes;
        self.refreshed += other.refreshed;
        self.first_takes += other.first_takes;
        self.remaps += other.remaps;
        self.over_kept += other.over_kept;
        self.over_pending += other.over_pending;
        self.over_shown += other.over_shown;
        self.early += other.early;
        self.in_flight += other.in_flight;
        self.indexed += other.indexed;
        self.indexed_title += other.indexed_title;
        self.indices_past += other.indices_past;
        self.counts_past += other.counts_past;
    }
}

/// The order buffers are said in: most proven events first, then most
/// possible ones, then most suspect draws, then the lower number; those
/// with none are left out. At most `most` of them.
pub(crate) fn ranked(mut buffers: Vec<(u64, Counts)>, most: usize) -> Vec<(u64, Counts)> {
    let key = |n: &Counts| (n.proven(), n.possible(), n.suspect);
    buffers.retain(|(_, n)| key(n) != (0, 0, 0));
    buffers.sort_by(|a, b| key(&b.1).cmp(&key(&a.1)).then(a.0.cmp(&b.0)));
    buffers.truncate(most);
    buffers
}

/// Whether a buffer changed last in frames `last` (0: never) changed within
/// `recent` frames before a draw of frame `frame`, or in it.
pub(crate) fn recently(last: &[u64; 4], frame: u64, recent: u64) -> bool {
    last.iter().any(|&at| at != 0 && at <= frame.saturating_add(1) && frame.saturating_sub(at) <= recent)
}

/// Of a direct indexed draw of `indices` indices from the `first` on, in an
/// index buffer view of `len` bytes of `size`-byte indices: whether its
/// indices reach past the view.
pub(crate) fn counts_past(indices: u32, first: u32, len: u64, size: u64) -> bool {
    u64::from(first) + u64::from(indices) > len / size.max(1)
}

/// What the trace knows of one copy.
#[derive(Default)]
struct Buffer {
    start: u64,
    len: u64,
    /// The copy, for its story, once a sampled draw read it.
    copy: std::sync::Weak<Shadow>,
    /// How often the writer or the frame of the last change changed.
    generation: u64,
    writer: Writer,
    /// The frame of the last change.
    changed: u64,
    /// The frames of the last shader write sent, landing, refresh and remap
    /// (0: none).
    last: [u64; 4],
    /// Lists that recorded a shader write to it and were not sent yet, with
    /// the frame they recorded it in.
    unsent: Vec<(usize, u64)>,
    n: Counts,
    /// The frame anything was last noted of it.
    touched: u64,
}

impl Buffer {
    fn wrote(&mut self, writer: Writer, frame: u64) {
        if self.writer != writer || self.changed != frame {
            self.generation += 1;
        }
        (self.writer, self.changed, self.touched) = (writer, frame, frame);
        if let Some(slot) = writer.slot() {
            self.last[slot] = frame.max(1);
        }
    }
}

#[derive(Default)]
struct Book {
    buffers: std::collections::HashMap<u64, Buffer>,
    /// When the lines were last said.
    said: u64,
    /// Draws sampled since, and those suspect for a buffer.
    draws: u64,
    suspect: u64,
    /// The second of the index budget, and the bytes read in it.
    second: u64,
    index_bytes: u64,
}

impl Book {
    fn buffer(&mut self, shadow: &Shadow) -> &mut Buffer {
        let (start, len) = shadow.span();
        self.buffers.entry(shadow.id()).or_insert_with(|| Buffer { start, len, ..Buffer::default() })
    }
}

/// A leaf lock: nothing is called while it is held.
static BOOK: Mutex<Option<Book>> = Mutex::new(None);

fn with_book<R>(f: impl FnOnce(&mut Book) -> R) -> R {
    let mut book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    f(book.get_or_insert_with(Book::default))
}

/// A list recorded that its shaders write `shadow` (`Shadow::gpu_writes`).
pub(crate) fn declared(shadow: &Shadow, list: &HostList) {
    let (key, frame) = (std::ptr::from_ref(list) as usize, crate::frame::current());
    with_book(|book| {
        let b = book.buffer(shadow);
        b.touched = frame;
        match b.unsent.iter_mut().find(|u| u.0 == key) {
            Some(u) => u.1 = frame,
            None => {
                if b.unsent.len() == UNSENT {
                    b.unsent.remove(0);
                }
                b.unsent.push((key, frame));
            }
        }
    });
}

/// A list was recorded with shaders that write `shadow` in place, or (`kept`)
/// a range of it the card keeps: nothing more is told of such a write.
pub(crate) fn direct(shadow: &Shadow, kept: bool) {
    let frame = crate::frame::current();
    with_book(|book| {
        let b = book.buffer(shadow);
        b.wrote(if kept { Writer::CardKept } else { Writer::InPlace }, frame);
        b.n.direct_writes += 1;
    });
}

/// A submission whose shaders write `shadow` is being sent
/// (`Shadow::writing`).
pub(crate) fn writing(shadow: &Shadow) {
    let frame = crate::frame::current();
    with_book(|book| {
        let b = book.buffer(shadow);
        b.wrote(Writer::Shader, frame);
        b.n.shader_writes += 1;
    });
}

/// What a shader wrote in `shadow` was put into title memory.
pub(crate) fn landed(shadow: &Shadow) {
    let frame = crate::frame::current();
    with_book(|book| {
        let b = book.buffer(shadow);
        b.wrote(Writer::Landed, frame);
        b.n.landings += 1;
    });
}

thread_local! {
    /// The runs a refresh on this thread is about to take (from, to, held
    /// before), from [`taking`] to [`took`].
    static RUNS: std::cell::RefCell<Vec<(usize, usize, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A refresh on this thread takes these runs of title memory (from, to,
/// whether the copy held them before) into a copy (`Shadow::copy_stale`).
pub(crate) fn taking(runs: impl Iterator<Item = (usize, usize, bool)>) {
    RUNS.with_borrow_mut(|kept| kept.extend(runs));
}

/// The refresh on this thread took its runs into `shadow` ([`taking`]), or,
/// with `whole`, that range of memory that is not watched.
pub(crate) fn took(shadow: &Shadow, whole: Option<(usize, usize)>) {
    let mut runs = RUNS.with_borrow_mut(std::mem::take);
    if let Some((from, to)) = whole {
        runs.clear();
        runs.push((from, to, true));
    }
    if runs.is_empty() {
        return;
    }
    // (Asked of the copy before the book is held.)
    let undeclared = shadow.unordered_shown() && !shadow.written();
    let mut n = Counts::default();
    let mut writer = Writer::Title;
    for &(from, to, known) in &runs {
        n.refreshes += 1;
        n.refreshed += (to - from) as u64;
        if !known {
            n.first_takes += 1;
            writer = Writer::First;
        }
        // (After the take: `Shadow::update` refreshes around both, so these
        // are writes declared while the refresh ran. Possible events.)
        n.over_kept += u64::from(shadow.card_kept_in(from, to));
        n.over_pending += u64::from(shadow.writes_pending_in(from, to));
        // (Every one, whether or not a shader stored there: possible.)
        n.over_shown += u64::from(undeclared);
    }
    if whole.is_some() {
        writer = Writer::Whole;
    }
    let frame = crate::frame::current();
    with_book(|book| {
        let b = book.buffer(shadow);
        b.wrote(writer, frame);
        b.n.add(&n);
    });
}

/// The title's pages `[at, at + len)` are mapped anew.
pub(crate) fn remapped(at: usize, len: usize) {
    let (from, to) = (at as u64, (at as u64).saturating_add(len as u64));
    let frame = crate::frame::current();
    with_book(|book| {
        for b in book.buffers.values_mut().filter(|b| b.start < to && from < b.start + b.len) {
            b.wrote(Writer::Remap, frame);
            b.n.remaps += 1;
        }
    });
}

/// What [`prepared`] takes of a sampled draw's read before it holds the
/// book.
struct Seen {
    shadow: std::sync::Arc<Shadow>,
    kind: Kind,
    /// The draw's frame and its list's place in the submission.
    frame: u64,
    place: usize,
    /// The range read, in title addresses, and whether a submission in
    /// flight writes in it.
    range: (usize, usize),
    in_flight: bool,
    /// A direct indexed draw's index buffer: whether its counts reach past
    /// the view, and what [`look`] needs.
    indexed: Option<(bool, Indexed)>,
}

/// A direct indexed draw's indices to read: the title address, the bytes,
/// the format, the base vertex and the elements of the draw's vertex views.
#[derive(Clone, Copy)]
struct Indexed {
    at: usize,
    len: usize,
    format: u32,
    base: i32,
    elements: Option<u64>,
}

/// Reads the indices of `indexed` on the CPU (the copy's bytes in the PC's
/// memory, else title memory's): how many are at or past the vertex views'
/// elements, and whether they were read from title memory. `None` if they
/// could not be read or no element count is known. No lock is held on the
/// bytes: another thread may be writing them (a landing, a refresh, the
/// title), so one look can see a buffer half written. The lines say so.
fn look(shadow: &Shadow, indexed: Indexed) -> Option<(u64, bool)> {
    let elements = indexed.elements?;
    let (start, end) = shadow.title_range();
    if indexed.at < start || indexed.at + indexed.len > end || indexed.len == 0 {
        return None;
    }
    let mut bytes = vec![0u8; indexed.len];
    let title = match shadow.pc_bytes() {
        Some(held) => {
            // SAFETY: inside the copy's mapping (the range lies in its title
            // range); the submission lock is held, and what lands meanwhile
            // is read as it is.
            unsafe { std::ptr::copy_nonoverlapping(held.add(indexed.at - start), bytes.as_mut_ptr(), indexed.len) };
            false
        }
        None => {
            if !crate::host::read_into(indexed.at as *const u8, &mut bytes) {
                return None;
            }
            true
        }
    };
    let (_, past, _) = indices_past(&bytes, indexed.format, indexed.base, elements)?;
    Some((past, title))
}

/// A submission is prepared (its refreshes run, its lists not sent yet):
/// its sampled draws are looked at, the lists that recorded shader writes
/// are sent from here on, and the lines are said when their time has come.
pub(super) fn prepared(runs: &[&HostList]) {
    let keys: Vec<usize> = runs.iter().map(|list| std::ptr::from_ref::<HostList>(list) as usize).collect();
    // Taken from the lists and asked of the copies before the book is held.
    let mut seen: Vec<Seen> = Vec::new();
    let mut draws = 0u64;
    let mut written: Vec<u64> = Vec::new();
    for (place, list) in runs.iter().enumerate() {
        let deferred = list.deferred();
        for step in &deferred.copies {
            if let Step::GpuWrite(shadow, ..) = step {
                written.push(shadow.id());
            }
        }
        for sample in &deferred.stale {
            draws += 1;
            // As the detector takes them (`staledraws::prepared`).
            let untyped = sample.reads.iter().any(|r| matches!(r.kind, Kind::View { raw: true, .. } | Kind::View { stride: 1.., .. }));
            let elements = if untyped { None } else { sample.reads.iter().filter_map(|r| r.kind.elements(r.len)).max() };
            for r in &sample.reads {
                let (start, end) = r.shadow.title_range();
                let (from, to) = ((r.address as usize).clamp(start, end), ((r.address + r.len) as usize).clamp(start, end));
                let indexed = match (r.kind, sample.indexed) {
                    (Kind::Index { format }, Some((indices, first, base))) => {
                        let size = if format == INDEX_32 { 4usize } else { 2 };
                        let at = (r.address as usize + first as usize * size).clamp(from, to);
                        let len = (indices as usize * size).min(to - at).min(INDEX_BYTES_A_DRAW) / size * size;
                        Some((counts_past(indices, first, r.len, size as u64), Indexed { at, len, format, base, elements }))
                    }
                    _ => None,
                };
                seen.push(Seen {
                    shadow: r.shadow.clone(),
                    kind: r.kind,
                    frame: sample.frame,
                    place,
                    range: (from, to),
                    in_flight: false,
                    indexed,
                });
            }
        }
    }
    // (Asked of the copies with the lists' own locks let go.)
    for s in &mut seen {
        let (from, to) = s.range;
        s.in_flight = from < to && s.shadow.writes_pending_in(from, to);
    }
    written.sort_unstable();
    written.dedup();
    let recent = recent();
    let (now, frame) = (now_ms(), crate::frame::current());
    // Which reads are suspect, and whether their indices may be read still.
    let suspects: Vec<(usize, bool)> = with_book(|book| {
        book.draws += draws;
        if now >= book.second + 1000 {
            (book.second, book.index_bytes) = (now, 0);
        }
        let mut suspects = Vec::new();
        for (i, s) in seen.iter().enumerate() {
            let b = book.buffer(&s.shadow);
            b.touched = frame;
            if b.copy.strong_count() == 0 {
                b.copy = std::sync::Arc::downgrade(&s.shadow);
            }
            b.n.draws += 1;
            let kind = match s.kind {
                Kind::Vertex { .. } => 0,
                Kind::Index { .. } => 1,
                Kind::View { .. } => 2,
                Kind::Root => 3,
                Kind::Arguments => 4,
            };
            b.n.kinds[kind] += 1;
            if !recently(&b.last, s.frame, recent) {
                continue;
            }
            b.n.suspect += 1;
            // A list that recorded a write to it before now and is neither
            // sent already nor in this submission up to the draw's list.
            if b.unsent.iter().any(|u| !keys[..=s.place].contains(&u.0)) {
                b.n.early += 1;
            }
            b.n.in_flight += u64::from(s.in_flight);
            let mut reads = false;
            if let Some((past, indexed)) = s.indexed {
                b.n.counts_past += u64::from(past);
                reads = indexed.elements.is_some() && indexed.len > 0;
            }
            suspects.push((i, reads));
        }
        book.suspect += suspects.len() as u64;
        // Whose indices are read: while the second's budget lasts.
        for (i, reads) in &mut suspects {
            let len = seen[*i].indexed.map_or(0, |(_, indexed)| indexed.len as u64);
            *reads = *reads && book.index_bytes + len <= INDEX_BYTES_A_SECOND;
            if *reads {
                book.index_bytes += len;
            }
        }
        // This submission's lists are sent from here on.
        for id in &written {
            if let Some(b) = book.buffers.get_mut(id) {
                b.unsent.retain(|u| !keys.contains(&u.0));
            }
        }
        suspects
    });
    // The indices, read with the book let go.
    let looked: Vec<(usize, u64, bool)> = suspects
        .into_iter()
        .filter(|&(_, reads)| reads)
        .filter_map(|(i, _)| {
            let (_, indexed) = seen[i].indexed?;
            look(&seen[i].shadow, indexed).map(|(past, title)| (i, past, title))
        })
        .collect();
    let lines = with_book(|book| {
        for &(i, past, title) in &looked {
            let b = book.buffer(&seen[i].shadow);
            b.n.indexed += 1;
            b.n.indexed_title += u64::from(title);
            b.n.indices_past += u64::from(past > 0);
        }
        if book.said == 0 {
            book.said = now;
        }
        (now >= book.said + LINE_MS).then(|| period(book, now, frame))
    });
    if let Some(lines) = lines {
        say(lines, frame, recent);
    }
}

/// What a period's lines are made of.
struct Period {
    secs: f64,
    draws: u64,
    suspect: u64,
    buffers: usize,
    all: Counts,
    ranked: Vec<(u64, Counts)>,
    /// Of the ranked ones: start, length, the copy, generation, writer and
    /// the frame of its change.
    told: Vec<(u64, u64, std::sync::Weak<Shadow>, u64, Writer, u64)>,
}

/// The period's counts taken out of the book, begun again.
fn period(book: &mut Book, now: u64, frame: u64) -> Period {
    let secs = (now - book.said).max(1) as f64 / 1000.0;
    book.said = now;
    let mut all = Counts::default();
    let mut buffers = Vec::with_capacity(book.buffers.len());
    for (&id, b) in &mut book.buffers {
        let n = std::mem::take(&mut b.n);
        all.add(&n);
        buffers.push((id, n));
        b.unsent.retain(|u| frame.saturating_sub(u.1) <= UNSENT_FRAMES);
    }
    let known = buffers.len();
    let ranked = ranked(buffers, SAID);
    let told = ranked
        .iter()
        .map(|(id, _)| {
            let b = &book.buffers[id];
            (b.start, b.len, b.copy.clone(), b.generation, b.writer, b.changed)
        })
        .collect();
    // Copies nothing was noted of for a long while are forgotten.
    book.buffers.retain(|_, b| frame.saturating_sub(b.touched) <= UNSENT_FRAMES);
    Period { secs, draws: std::mem::take(&mut book.draws), suspect: std::mem::take(&mut book.suspect), buffers: known, all, ranked, told }
}

/// The lines of a period.
fn say(p: Period, frame: u64, recent: u64) {
    let a = &p.all;
    tracing::info!(
        "geometry trace (VICTORY_GEOMETRY_TRACE) in {:.1} s: {} draws sampled, {} reads of a buffer written, refreshed or remapped in the \
         {recent} frames before ({} buffers known); shader writes sent {}, recorded in place or into ranges the card keeps {}, landed in \
         title memory {}, refreshes that took bytes {} ({:.2} MB, {} first takes), page remaps {}. PROVEN events {}: {} indexed draws \
         past their index buffer, {} index buffers with indices past the vertex views' elements (of {} read, {} from title memory; \
         read with no lock, so a single one may be a buffer half written). POSSIBLE events {} (not told from the harmless case): {} \
         refreshes of a range that bytes the card keeps overlapped after the take and {} that a submission in flight overlapped (a \
         write declared while the refresh ran; whether bytes were replaced is not known), {} refreshes into copies with unordered \
         views no shader was declared to write (every such refresh, stored to or not), {} draws sent before a list that had recorded \
         a write to their buffer (also the title's own order of lists recorded side by side). Not events: {} draws read a range in \
         flight. Not known at all: which bytes of a page the title wrote, and stores through views nobody declared. {} buffers below",
        p.secs,
        p.draws,
        p.suspect,
        p.buffers,
        a.shader_writes,
        a.direct_writes,
        a.landings,
        a.refreshes,
        a.refreshed as f64 / 1e6,
        a.first_takes,
        a.remaps,
        a.proven(),
        a.counts_past,
        a.indices_past,
        a.indexed,
        a.indexed_title,
        a.possible(),
        a.over_kept,
        a.over_pending,
        a.over_shown,
        a.early,
        a.in_flight,
        p.ranked.len(),
    );
    for (rank, ((id, n), (start, len, copy, generation, writer, changed))) in p.ranked.iter().zip(p.told).enumerate() {
        let story = copy.upgrade().map_or_else(|| format!("copy {id} of {start:#x}+{len:#x} (let go)"), |copy| copy.story());
        tracing::info!(
            "geometry trace buffer {}: {story}; last changed by {} {} frames ago, generation {generation}; PROVEN {}: {} draws past \
             the index buffer, {} index looks with indices past the vertices (of {}); POSSIBLE {}: {} refreshes overlapped by bytes \
             the card keeps, {} by a range in flight, {} into a copy with undeclared unordered views, {} draws sent before a recorded \
             write; sampled draws read it {} times ({} suspect, {} of a range in flight): as vertex buffer {}, index buffer {}, \
             buffer view {}, root view {}, indirect arguments {}; shader writes sent {}, recorded in place or kept {}, landed {}, \
             refreshes {} ({:.2} MB, {} first takes), remaps {}",
            rank + 1,
            writer.text(),
            frame.saturating_sub(changed),
            n.proven(),
            n.counts_past,
            n.indices_past,
            n.indexed,
            n.possible(),
            n.over_kept,
            n.over_pending,
            n.over_shown,
            n.early,
            n.draws,
            n.suspect,
            n.in_flight,
            n.kinds[0],
            n.kinds[1],
            n.kinds[2],
            n.kinds[3],
            n.kinds[4],
            n.shader_writes,
            n.direct_writes,
            n.landings,
            n.refreshes,
            n.refreshed as f64 / 1e6,
            n.first_takes,
            n.remaps,
        );
    }
}

/// For tests: what the trace counted of `shadow` since the lines were last
/// said, with who changed it last and its generation.
#[cfg(test)]
pub(crate) fn test_counts(shadow: &Shadow) -> (Counts, Writer, u64) {
    with_book(|book| book.buffers.get(&shadow.id()).map_or((Counts::default(), Writer::Nobody, 0), |b| (b.n, b.writer, b.generation)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_off_unless_set() {
        assert_eq!(parse(None), 0);
        assert_eq!(parse(Some("")), 0);
        assert_eq!(parse(Some("0")), 0);
        assert_eq!(parse(Some("1")), 1);
        assert_eq!(parse(Some(" 2 ")), 2);
        assert_eq!(parse(Some("yes")), 1);
    }

    #[test]
    fn a_draw_is_suspect_shortly_after_a_change_only() {
        // Never changed.
        assert!(!recently(&[0; 4], 100, 8));
        // Refreshed in the draw's frame, 8 frames before, 9 before.
        assert!(recently(&[0, 0, 100, 0], 100, 8));
        assert!(recently(&[0, 0, 92, 0], 100, 8));
        assert!(!recently(&[0, 0, 91, 0], 100, 8));
        // Any of the four counts.
        assert!(recently(&[91, 50, 3, 99], 100, 8));
        // A change of the frame after the draw's own (the draw was recorded
        // in one frame and sent in the next) counts; a later one does not.
        assert!(recently(&[101, 0, 0, 0], 100, 8));
        assert!(!recently(&[103, 0, 0, 0], 100, 8));
    }

    #[test]
    fn buffers_are_ranked_by_proven_events_then_possible_ones() {
        let n = |proven: u64, possible: u64, suspect: u64| Counts { counts_past: proven, early: possible, suspect, ..Counts::default() };
        let buffers = vec![(1, n(0, 0, 0)), (2, n(0, 0, 9)), (3, n(0, 50, 1)), (4, n(1, 0, 0)), (5, n(1, 2, 0)), (6, n(0, 50, 1)), (7, n(3, 0, 0))];
        let ids: Vec<u64> = ranked(buffers, 6).iter().map(|r| r.0).collect();
        // One proven event is before any number of possible ones; the one
        // with nothing is left out; equals in the order of their numbers.
        assert_eq!(ids, [7, 5, 4, 3, 6, 2]);
    }

    #[test]
    fn every_kind_of_event_is_in_one_class() {
        let n = Counts { over_kept: 1, over_pending: 2, over_shown: 4, early: 8, indices_past: 16, counts_past: 32, in_flight: 64, suspect: 128, ..Counts::default() };
        assert_eq!((n.proven(), n.possible()), (48, 15));
        let mut sum = n;
        sum.add(&n);
        assert_eq!((sum.proven(), sum.possible(), sum.in_flight, sum.suspect), (96, 30, 128, 256));
    }

    #[test]
    fn a_generation_is_a_change_of_writer_or_frame() {
        let mut b = Buffer::default();
        b.wrote(Writer::Title, 10);
        b.wrote(Writer::Title, 10);
        assert_eq!((b.generation, b.last), (1, [0, 0, 10, 0]));
        b.wrote(Writer::Shader, 10);
        b.wrote(Writer::Landed, 11);
        b.wrote(Writer::Remap, 11);
        b.wrote(Writer::Whole, 12);
        assert_eq!((b.generation, b.writer, b.last), (5, Writer::Whole, [10, 11, 12, 11]));
        // A write in place is a shader's, noted when it was recorded.
        b.wrote(Writer::InPlace, 14);
        assert_eq!((b.generation, b.last), (6, [14, 11, 12, 11]));
    }

    #[test]
    fn an_indexed_draw_past_its_view() {
        // 100 16-bit indices in 200 bytes.
        assert!(!counts_past(100, 0, 200, 2));
        assert!(!counts_past(40, 60, 200, 2));
        assert!(counts_past(41, 60, 200, 2));
        assert!(counts_past(1, u32::MAX, 200, 2));
        // 32-bit: 50 indices.
        assert!(counts_past(51, 0, 200, 4));
    }
}
