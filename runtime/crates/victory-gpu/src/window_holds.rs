//! Windows of title memory that nothing but the pass over the heap's views
//! asks for, and what holds them: for the memory accounts line
//! (`crate::membreak`, release builds too; `VICTORY_WINDOW_HOLDS=1`, off by
//! default).
//!
//! A window outside buffers is let go when only the table of windows holds
//! its copy, only the copy holds its buffer, and nothing asked for it in a
//! while (`crate::shadow::let_go_idle`). RC3 kept some 770 windows of asks
//! with a length (1.0 to 1.1 GB of the PC's memory) and 600 MB of windows in
//! card memory that RC2 let go of 20 s after the world streamed in (sessions
//! of 2026-12-02), and no counter said what held them.
//!
//! The pass over a heap's buffer views (`crate::draw`) looks every slot's
//! copy up again every sixteenth pass, and a lookup is an asking: a window a
//! slot's record names is never idle by `Shadow::used`. So a copy has a
//! second moment, of the last asking that was not that pass's
//! (`crate::shadow::beside_pass`), and the count goes by that.
//!
//! **Not asked for is not unused.** A window shaders read only by an index
//! into the heap is asked for by nothing but the pass, which brings it up to
//! date every frame: all of those are counted here, under the first holder.
//! The count says what holds a window, never that it may go.
//!
//! The holders are what the walk can prove ([`Holder`]). Only the
//! shader-visible view heaps are walked, each for the copy the pass keeps
//! per buffer slot and for the buffer the slot shows; another hold of a
//! copy or of a buffer is a count, with no name.
//!
//! The cost is why it is off by default: every buffer slot of the heaps is
//! looked at (83,000) on the memory thread, the pass's table is taken a
//! [`PIECE`] at a time, the table of windows in pieces too. The line says
//! what it took and the longest each lock was held.

/// Where a window lies (the memory line's "by where they lie").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// The PC's memory, asked for with a length.
    Sized,
    /// The PC's memory, asked for without one (a root view's tail).
    Tail,
    /// Card memory the CPU maps.
    Mapped,
    /// In place, or with a side on the card.
    Other,
}

/// A window alive, as the table of windows had it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    /// Its copy (the address of the `Shadow`), and its host buffer.
    pub(crate) copy: usize,
    pub(crate) buffer: usize,
    /// Its title address and bytes.
    pub(crate) start: u64,
    pub(crate) bytes: u64,
    pub(crate) place: Place,
    /// Seconds since anything but the pass over the heap's views asked for
    /// it, if that is four frames back too (as the sweep counts idle).
    pub(crate) unasked_s: Option<u64>,
    /// Whether a lookup of any kind stamped it within [`SHORT_S`]: with
    /// `unasked_s` long, the pass's lookups alone did.
    pub(crate) stamped: bool,
    /// A window with one buffer, only ever asked for with a length: the kind
    /// `VICTORY_PASS_SHOWN_ONLY` keeps no copy of for a slot that shows
    /// another buffer (`crate::draw::pass_keeps`).
    pub(crate) plain_sized: bool,
    /// Who holds the copy beside the table of windows, and the buffer
    /// beside the copy.
    pub(crate) copy_holders: u32,
    pub(crate) buffer_holders: u32,
    /// Of the copy's holders, those that are lists' root views
    /// (`crate::draw::RootSlots`): of lists open, closed and not sent, sent
    /// and not reset since.
    pub(crate) root_holds: [u32; 3],
}

/// What of the heaps holds a window: found by walking them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    /// Slots whose copy the pass keeps, and the first of them; of them,
    /// those that show the window's buffer, those of a heap the pass went
    /// over since the line before, those of a heap a list bound since then,
    /// and those that show another buffer through a view that is not an
    /// unordered one.
    pub(crate) pass: u32,
    pub(crate) pass_slot: u32,
    pub(crate) pass_shown: u32,
    pub(crate) pass_passed: u32,
    pub(crate) pass_bound: u32,
    pub(crate) pass_other: u32,
    /// Title slots that show the window's buffer, and the first.
    pub(crate) slots: u32,
    pub(crate) slot: u32,
}

/// What is known of a heap since the line before: whether the pass went
/// over it (its count of passes moved), and whether a list bound it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Heap {
    pub(crate) passed: bool,
    pub(crate) bound: bool,
}

/// What holds a window nothing but the pass asks for, the first that
/// applies. Each says what the walk proves, and no more: only the
/// shader-visible view heaps are walked, and a hold of the copy is a count.
/// None says a window is not read: a heap bound and not passed over is read
/// all the same (the pass runs for one heap a frame unless
/// `VICTORY_SWEEP_PER_HEAP=1`), and a heap not bound in ten seconds may be
/// bound in the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Holder {
    /// The pass keeps its copy for a slot that shows its buffer, of a heap
    /// the pass went over since the line before. NOT idle by this alone:
    /// a window shaders read only by an index into the heap is asked for
    /// by nothing but the pass, which brings it up to date every frame.
    PassShownPassed,
    /// The same, of a heap the pass did not go over since the line before
    /// and a list bound since then: shaders may read it by index, and the
    /// pass did not bring it up to date.
    PassShownBound,
    /// The same, of a heap the pass did not go over and no list bound since
    /// the line before.
    PassShownUnbound,
    /// The pass keeps its copy only for slots that show another buffer,
    /// through views that are not unordered ones, and it is a window with
    /// one buffer only ever asked for with a length: what
    /// `VICTORY_PASS_SHOWN_ONLY` keeps no copy of.
    PassOtherDropped,
    /// The pass keeps its copy for no slot that shows its buffer, and
    /// `VICTORY_PASS_SHOWN_ONLY` keeps it too: a slot shows nothing yet
    /// (it is made later, of this copy), or its view is an unordered one, or
    /// the window is a tail, in place or with a side on the card.
    PassOtherKept,
    /// Its copy is held, beside the table of windows, by lists' root views
    /// alone (a list keeps the copy of each root view it bound until it is
    /// reset), one of the lists open: being recorded.
    RootOpen,
    /// The same, none of the lists open and one closed and not sent.
    RootClosed,
    /// The same, every one of the lists sent and not reset since: the list
    /// may be executed again as it is, and only then is the copy read.
    RootSent,
    /// Its copy is held beside the table of windows, the pass's and lists'
    /// root views.
    CopyElse,
    /// A title slot of a shader-visible view heap shows its buffer; the pass
    /// keeps no copy of it.
    Slot,
    /// Its buffer is held beside its copy, by nothing the walk saw.
    BufferElse,
    /// Nothing: the sweep's to let go when its time is up.
    Nothing,
}

/// How many holders there are.
pub(crate) const HOLDERS: usize = 12;

impl Holder {
    pub(crate) const ALL: [Holder; HOLDERS] = [
        Holder::PassShownPassed,
        Holder::PassShownBound,
        Holder::PassShownUnbound,
        Holder::PassOtherDropped,
        Holder::PassOtherKept,
        Holder::RootOpen,
        Holder::RootClosed,
        Holder::RootSent,
        Holder::CopyElse,
        Holder::Slot,
        Holder::BufferElse,
        Holder::Nothing,
    ];

    fn text(self) -> &'static str {
        match self {
            Holder::PassShownPassed => {
                "the pass over a heap's views, for a slot that shows it, the heap passed over since the line before (NOT IDLE BY THIS: \
                 windows shaders read by an index into the heap are here, asked for by nothing but the pass and brought up to date by it \
                 every frame)"
            }
            Holder::PassShownBound => {
                "the same, the heap not passed over since the line before and bound by a list since then (may be read by index all the \
                 same: the pass goes over one heap a frame unless VICTORY_SWEEP_PER_HEAP=1)"
            }
            Holder::PassShownUnbound => {
                "the same, the heap not passed over and bound by no list since the line before (proven for that time only; the pass's \
                 table keeps the copy)"
            }
            Holder::PassOtherDropped => {
                "the pass, only for slots that show another buffer through views that are not unordered, the window one buffer only \
                 ever asked for with a length (what VICTORY_PASS_SHOWN_ONLY=1 keeps no copy of)"
            }
            Holder::PassOtherKept => {
                "the pass, for no slot that shows it, kept with VICTORY_PASS_SHOWN_ONLY too (a slot shows nothing yet, or its view is \
                 unordered, or the window is a tail, in place or with a side on the card)"
            }
            Holder::RootOpen => "the copy held by lists' root views alone (a list keeps the copy of each root view it bound until it is reset), one of the lists open",
            Holder::RootClosed => "the same, no list open and one closed and not sent",
            Holder::RootSent => "the same, every list sent and not reset since (read again only if the title executes the list again as it is)",
            Holder::CopyElse => "the copy held beside the table of windows, the pass's and lists' root views (not named: a recording, a flight or a refresh waiting)",
            Holder::Slot => "a title slot of a shader-visible view heap alone",
            Holder::BufferElse => "the buffer held beside its copy by nothing the walk saw (not named: not a title slot of a shader-visible view heap)",
            Holder::Nothing => "nothing (the sweep's)",
        }
    }
}

/// What holds `window`, by what the heaps' walk found of it. The pass
/// first: while it keeps the copy nothing else decides. Then what else
/// holds the copy, then the buffer.
pub(crate) fn holder(window: &Window, found: Found) -> Holder {
    if found.pass > 0 {
        return if found.pass_shown > 0 {
            match (found.pass_passed > 0, found.pass_bound > 0) {
                (true, _) => Holder::PassShownPassed,
                (false, true) => Holder::PassShownBound,
                (false, false) => Holder::PassShownUnbound,
            }
        } else if window.plain_sized && found.pass_other == found.pass {
            Holder::PassOtherDropped
        } else {
            Holder::PassOtherKept
        };
    }
    if window.copy_holders > 0 {
        // (Two counts read a moment apart: a list that took or gave up a
        // hold between them puts the window under the other name once.)
        let [open, closed, _sent] = window.root_holds;
        return if window.root_holds.iter().sum::<u32>() < window.copy_holders {
            Holder::CopyElse
        } else if open > 0 {
            Holder::RootOpen
        } else if closed > 0 {
            Holder::RootClosed
        } else {
            Holder::RootSent
        };
    }
    if found.slots > 0 {
        return Holder::Slot;
    }
    if window.buffer_holders > 0 {
        return Holder::BufferElse;
    }
    Holder::Nothing
}

/// Windows and their bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sum {
    pub(crate) windows: u64,
    pub(crate) bytes: u64,
}

impl Sum {
    fn add(&mut self, bytes: u64) {
        self.windows += 1;
        self.bytes += bytes;
    }
}

/// Which memory a place is: the PC's (RAM), the card's that the CPU maps,
/// or in place or with a side on the card.
pub(crate) fn memory(place: Place) -> usize {
    match place {
        Place::Sized | Place::Tail => 0,
        Place::Mapped => 1,
        Place::Other => 2,
    }
}

/// The windows nothing but the pass asked for: for [`SHORT_S`] and for
/// [`LONG_S`], the longest of them in seconds, and those of [`LONG_S`] by
/// where they lie and by what holds them, each holder's by [`memory`], with
/// one of each holder to look at (the window and what was found of it).
#[derive(Clone, Debug, Default)]
pub(crate) struct Count {
    pub(crate) short: Sum,
    pub(crate) long: Sum,
    pub(crate) oldest_s: u64,
    pub(crate) places: [Sum; 4],
    pub(crate) holders: [[Sum; 3]; HOLDERS],
    /// Of those nothing holds: stamped by the pass's lookups, which keep
    /// no hold of them (they stay for as long as the pass looks: what a
    /// lookup of the view's own copy without its window would let go).
    pub(crate) stamped_unheld: Sum,
    pub(crate) examples: [Option<(Window, Found)>; HOLDERS],
}

/// Not asked for this long is counted, and this long is looked at closer.
pub(crate) const SHORT_S: u64 = 10;
pub(crate) const LONG_S: u64 = 60;

/// The windows of `windows` not asked for in [`LONG_S`]: those the heaps
/// are walked for.
pub(crate) fn wanted(windows: &[Window]) -> impl Iterator<Item = &Window> {
    windows.iter().filter(|w| w.unasked_s.is_some_and(|s| s >= LONG_S))
}

/// Counts `windows`; `found` says what the heaps hold of a window's copy
/// and buffer (asked only for the [`wanted`]).
pub(crate) fn count(windows: &[Window], found: impl Fn(&Window) -> Found) -> Count {
    let mut out = Count::default();
    for w in windows {
        let Some(s) = w.unasked_s else { continue };
        if s < SHORT_S {
            continue;
        }
        out.short.add(w.bytes);
        out.oldest_s = out.oldest_s.max(s);
        if s < LONG_S {
            continue;
        }
        out.long.add(w.bytes);
        out.places[w.place as usize].add(w.bytes);
        let f = found(w);
        let h = holder(w, f) as usize;
        out.holders[h][memory(w.place)].add(w.bytes);
        if h == Holder::Nothing as usize && w.stamped {
            out.stamped_unheld.add(w.bytes);
        }
        // The largest of each: the one worth a look.
        if out.examples[h].is_none_or(|(e, _)| e.bytes < w.bytes) {
            out.examples[h] = Some((*w, f));
        }
    }
    out
}

/// What the heaps hold of the windows walked for, by copy and by buffer;
/// the slots looked at; and the longest a pass's table was locked for it.
#[derive(Debug, Default)]
pub(crate) struct Walked {
    pub(crate) by_copy: std::collections::HashMap<usize, Found>,
    pub(crate) by_buffer: std::collections::HashMap<usize, Found>,
    pub(crate) slots: u64,
    pub(crate) longest_lock: std::time::Duration,
}

/// Slots looked at under one taking of a pass's table: the pass waits for
/// no more than these (some 10 us).
pub(crate) const PIECE: usize = 2048;

/// Walks the buffer slots `slots` of one heap for the windows whose copies
/// (each with its buffer) are `copies` and whose buffers are `buffers`.
/// `table` is the pass's, locked a [`PIECE`] at a time and never while a
/// slot's own lock is taken; `kept` says the copy it keeps for a slot;
/// `shown` what a slot shows (under the slot's own lock); `unordered`
/// whether a slot's view is an unordered one (asked only for a slot that
/// shows another buffer than the copy kept for it); `heap`: what is known
/// of this heap since the line before.
#[allow(clippy::too_many_arguments)]
pub(crate) fn walk_heap<T>(
    slots: &[u32],
    heap: Heap,
    copies: &std::collections::HashMap<usize, usize>,
    buffers: &std::collections::HashSet<usize>,
    table: &std::sync::Mutex<T>,
    kept: impl Fn(&T, u32) -> Option<usize>,
    shown: impl Fn(u32) -> Option<usize>,
    unordered: impl Fn(u32) -> bool,
    out: &mut Walked,
) {
    let mut passed: Vec<(u32, usize)> = Vec::new();
    for piece in slots.chunks(PIECE) {
        passed.clear();
        {
            let table = table.lock().unwrap_or_else(|e| e.into_inner());
            let locked = std::time::Instant::now();
            passed.extend(piece.iter().filter_map(|&slot| Some((slot, kept(&table, slot).filter(|copy| copies.contains_key(copy))?))));
            out.longest_lock = out.longest_lock.max(locked.elapsed());
        }
        let mut passed = passed.iter().peekable();
        for &slot in piece {
            let shows = shown(slot);
            if let Some(&&(_, copy)) = passed.peek().filter(|(s, _)| *s == slot) {
                passed.next();
                let found = out.by_copy.entry(copy).or_default();
                if found.pass == 0 {
                    found.pass_slot = slot;
                }
                found.pass += 1;
                found.pass_passed += u32::from(heap.passed);
                found.pass_bound += u32::from(heap.bound);
                // Whether the slot the pass keeps it for shows its buffer,
                // or another one (through what kind of view), or none.
                let own = copies.get(&copy).copied();
                found.pass_shown += u32::from(shows.is_some() && shows == own);
                found.pass_other += u32::from(shows.is_some() && shows != own && !unordered(slot));
            }
            if let Some(buffer) = shows.filter(|buffer| buffers.contains(buffer)) {
                let found = out.by_buffer.entry(buffer).or_default();
                if found.slots == 0 {
                    found.slot = slot;
                }
                found.slots += 1;
            }
        }
        out.slots += piece.len() as u64;
    }
}

const MIB: u64 = 1 << 20;

/// What a counting took: all of it, the longest a pass's table was locked,
/// the longest the table of windows was read-locked, and the slots walked.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Took {
    pub(crate) all: std::time::Duration,
    pub(crate) pass_lock: std::time::Duration,
    pub(crate) windows_lock: std::time::Duration,
    pub(crate) slots: u64,
}

/// The memory accounts line's part for `count`, or that it is off.
pub(crate) fn text(count: Option<(&Count, Took)>) -> String {
    let Some((c, took)) = count else {
        return "WINDOWS NOT ASKED FOR by anything but the pass over the heap's views: not counted (VICTORY_WINDOW_HOLDS=1 counts them, by \
                where they lie and by what holds them: milliseconds on the memory thread with each line)"
            .to_owned();
    };
    let sum = |s: Sum| format!("{} {} MB", s.windows, s.bytes / MIB);
    let holders = Holder::ALL
        .iter()
        .map(|&h| {
            let by = c.holders[h as usize];
            let all = Sum { windows: by.iter().map(|s| s.windows).sum(), bytes: by.iter().map(|s| s.bytes).sum() };
            let example = c.examples[h as usize].map_or(String::new(), |(w, f)| {
                let slot = match h {
                    Holder::PassShownPassed | Holder::PassShownBound | Holder::PassShownUnbound | Holder::PassOtherDropped | Holder::PassOtherKept => {
                        format!(", slot {} of {} the pass keeps it for", f.pass_slot, f.pass)
                    }
                    Holder::Slot => format!(", slot {} of {} that show it", f.slot, f.slots),
                    _ => String::new(),
                };
                format!(
                    "; the largest {:#x}+{:#x}, {} s{slot}, its copy held by {} more ({} of them root views of lists open, {} closed, {} sent), its buffer by {}",
                    w.start,
                    w.bytes,
                    w.unasked_s.unwrap_or(0),
                    w.copy_holders,
                    w.root_holds[0],
                    w.root_holds[1],
                    w.root_holds[2],
                    w.buffer_holders
                )
            });
            format!(
                "{}: {} (in the PC's memory {}, in card memory the CPU maps {}, in place or with a side on the card {}{example})",
                h.text(),
                sum(all),
                sum(by[0]),
                sum(by[1]),
                sum(by[2]),
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "WINDOWS NOT ASKED FOR by anything but the pass over the heap's views (VICTORY_WINDOW_HOLDS=1; not asked for is not unused, and \
         no holder here says a window is not read: see the first three): for {SHORT_S} s {}, for {LONG_S} s {}, the longest {} s; those of {LONG_S} s by where they lie: the PC's \
         memory, asks with a length {}, without one {}; card memory the CPU maps {}; others {}; by what holds them: {holders}; of those \
         nothing holds, kept from the sweep by the pass's lookups alone (stamped and not kept) {}; counted in {:.2} ms, {} slots walked, a \
         pass's table locked for {} us at most, the table of windows read-locked for {} us at most",
        sum(c.short),
        sum(c.long),
        c.oldest_s,
        sum(c.places[Place::Sized as usize]),
        sum(c.places[Place::Tail as usize]),
        sum(c.places[Place::Mapped as usize]),
        sum(c.places[Place::Other as usize]),
        sum(c.stamped_unheld),
        took.all.as_secs_f64() * 1e3,
        took.slots,
        took.pass_lock.as_micros(),
        took.windows_lock.as_micros(),
    )
}

/// Whether the windows nothing asks for are counted with the memory line
/// (`VICTORY_WINDOW_HOLDS=1`; off by default: the count walks every buffer
/// slot of the view heaps on the memory thread, and takes each pass's table
/// a [`PIECE`] at a time. The copies' second moment is kept either way).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WINDOW_HOLDS").is_some_and(|v| v == "1"))
}

/// Since the start, for `VICTORY_PASS_SHOWN_ONLY`: the pass's five counts
/// (`crate::draw::PASS_SHOWN_ONLY`), then windows the sweep let go of after
/// the pass kept no hold of them, their bytes, and those of them made again
/// within 10 s and their bytes.
pub(crate) type PassCounts = [u64; 9];

#[cfg(windows)]
fn pass_counts() -> PassCounts {
    let mut out = [0; 9];
    for (to, from) in out.iter_mut().zip(&crate::draw::PASS_SHOWN_ONLY) {
        *to = from.load(std::sync::atomic::Ordering::Relaxed);
    }
    out[5..].copy_from_slice(&crate::shadow::unkept_counts());
    out
}

/// `now` with what was added since the last line.
#[cfg(windows)]
fn since_last(now: PassCounts) -> (PassCounts, PassCounts) {
    static LAST: std::sync::Mutex<PassCounts> = std::sync::Mutex::new([0; 9]);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let added = std::array::from_fn(|i| now[i].saturating_sub(last[i]));
    *last = now;
    (now, added)
}

/// The line's part for the pass that keeps only what its slot shows: since
/// the start, and (since the last line).
pub(crate) fn pass_text((all, added): (PassCounts, PassCounts)) -> String {
    format!(
        "THE PASS KEEPS ONLY WHAT ITS SLOT SHOWS (VICTORY_PASS_SHOWN_ONLY=1; off unless counts move), since the start (since the last \
         line): slots no copy was kept for {} ({}), windows first not kept so {} {} MB ({} {} MB), lookups not done {} ({}), such slots \
         looked at anew because they showed another buffer {} ({}); of those windows the sweep let go {} {} MB ({} {} MB), made again \
         within 10 s {} {} MB ({} {} MB)",
        all[0], added[0], all[1], all[2] / MIB, added[1], added[2] / MIB, all[3], added[3], all[4], added[4],
        all[5], all[6] / MIB, added[5], added[6] / MIB, all[7], all[8] / MIB, added[7], added[8] / MIB,
    )
}

/// The line's part for the sweep of windows: the idle time it last went by,
/// and what it let go since the start (`now`) and since the line before
/// (`was`: at that line).
pub(crate) fn sweep_text(idle_ms: u64, now: [u64; 2], was: [u64; 2]) -> String {
    format!(
        "THE SWEEP OF WINDOWS: idle time in force {idle_ms} ms; let go since the start {} {} MB, since the line before {} {} MB",
        now[0],
        now[1] / MIB,
        now[0].saturating_sub(was[0]),
        now[1].saturating_sub(was[1]) / MIB,
    )
}

/// The memory accounts line's part: the count if it is on ([`on`]: the
/// table of windows is looked at in pieces, then each view heap for the
/// windows not asked for in [`LONG_S`]; the looks are moments apart, and a
/// window that went between them is held by nothing), then the counts that
/// cost nothing to read.
#[cfg(windows)]
pub(crate) fn line() -> String {
    let mut line = if on() {
        let began = std::time::Instant::now();
        let (windows, windows_lock) = crate::shadow::windows_asked();
        let copies: std::collections::HashMap<usize, usize> = wanted(&windows).map(|w| (w.copy, w.buffer)).collect();
        let buffers: std::collections::HashSet<usize> = wanted(&windows).map(|w| w.buffer).collect();
        let walked = if copies.is_empty() { Walked::default() } else { crate::descriptor::window_holds(&copies, &buffers) };
        let counted = count(&windows, |w| {
            let pass = walked.by_copy.get(&w.copy).copied().unwrap_or_default();
            let slots = walked.by_buffer.get(&w.buffer).copied().unwrap_or_default();
            Found { slots: slots.slots, slot: slots.slot, ..pass }
        });
        let took = Took { all: began.elapsed(), pass_lock: walked.longest_lock, windows_lock, slots: walked.slots };
        text(Some((&counted, took)))
    } else {
        text(None)
    };
    line.push_str(". ");
    line.push_str(&pass_text(since_last(pass_counts())));
    line.push_str(". ");
    let [idle_ms, let_go, bytes] = crate::shadow::sweep_counts();
    static LAST: std::sync::Mutex<[u64; 2]> = std::sync::Mutex::new([0; 2]);
    let was = std::mem::replace(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner()), [let_go, bytes]);
    line.push_str(&sweep_text(idle_ms, [let_go, bytes], was));
    line.push_str(". ");
    let (counts, standing) = crate::shadow::within_counts();
    line.push_str(&within_text(crate::shadow::within(), counts, standing));
    if on() || crate::shadow::within() {
        let (windows, bytes) = crate::shadow::within_reach();
        line.push_str(&format!("; windows alive now that lie wholly in a longer live window of their cell (each a second copy) {windows} {} MB", bytes / MIB));
    }
    let keeps: [u64; 4] = std::array::from_fn(|i| crate::list::SENT_KEEPS[i].load(std::sync::atomic::Ordering::Relaxed));
    line.push_str(". ");
    line.push_str(&sent_text(on(), crate::list::SENT_AGAIN.load(std::sync::atomic::Ordering::Relaxed), keeps));
    line
}

/// What lists sent and not reset keep (`crate::list::SENT_KEEPS`; a count,
/// nothing is let go), and how often a list was sent again as it is.
pub(crate) fn sent_text(on: bool, again: u64, keeps: [u64; 4]) -> String {
    format!(
        "LISTS SENT AGAIN WITHOUT A RESET, since the start: {again} (such a list reads what it holds a second time). WHAT SENT LISTS KEEP (a count, nothing is let go; {}), since the start: recordings whose every submission landed before their list's reset {}, the windows their root views held then {} {} MB (each once a recording; the same window under several), of those recordings sent again later {}",
        if on { "VICTORY_WINDOW_HOLDS=1" } else { "not counted without VICTORY_WINDOW_HOLDS=1" },
        keeps[0],
        keeps[1],
        keeps[2] / MIB,
        keeps[3],
    )
}

/// The windows not made because a live window holds them
/// (`VICTORY_WINDOW_WITHIN=1`, `crate::shadow::within`): `counts` since the
/// start, and the choices standing now.
pub(crate) fn within_text(on: bool, counts: [u64; 5], standing: u64) -> String {
    format!(
        "WINDOWS SERVED FROM A LONGER ONE (VICTORY_WINDOW_WITHIN=1; {}), since the start: windows not made because a live window holds all of them {} {} MB, standing now {standing}, lookups answered from a standing choice {}, choices ended because their window went {}, windows made and given up for a choice that came meanwhile {}",
        if on { "on" } else { "off, and nothing here moves" },
        counts[0],
        counts[1] / MIB,
        counts[2],
        counts[3],
        counts[4],
    )
}

/// Whether the pass went over the heap at `heap` (its address) since this
/// was last asked of it: `passes` is its count of passes now.
pub(crate) fn passed_since(heap: usize, passes: u64) -> bool {
    static SEEN: std::sync::Mutex<Option<std::collections::HashMap<usize, u64>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.get_or_insert_with(Default::default).insert(heap, passes).is_none_or(|before| before != passes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(copy: usize, bytes: u64, place: Place, unasked_s: Option<u64>, holders: (u32, u32)) -> Window {
        Window { copy, buffer: copy + 1, start: copy as u64 * 0x10_0000, bytes, place, unasked_s, stamped: copy % 2 == 1, plain_sized: !matches!(place, Place::Tail | Place::Other), copy_holders: holders.0, buffer_holders: holders.1, root_holds: [0; 3] }
    }

    #[test]
    fn the_pass_is_named_first_by_what_its_slot_shows_and_whether_its_heap_was_passed() {
        let w = window(1, MIB, Place::Sized, Some(90), (3, 2));
        let shown = Found { pass: 2, pass_slot: 7, pass_shown: 1, pass_passed: 2, pass_bound: 2, slots: 1, slot: 7, ..Found::default() };
        assert_eq!(holder(&w, shown), Holder::PassShownPassed);
        assert_eq!(holder(&w, Found { pass_bound: 0, ..shown }), Holder::PassShownPassed);
        // Not passed over: bound (a second heap of a frame is read all the
        // same) apart from bound by no list.
        assert_eq!(holder(&w, Found { pass_passed: 0, ..shown }), Holder::PassShownBound);
        assert_eq!(holder(&w, Found { pass_passed: 0, pass_bound: 0, ..shown }), Holder::PassShownUnbound);
        // No slot shows it: what the switch drops stands alone.
        let other = Found { pass: 2, pass_slot: 7, pass_other: 2, pass_passed: 2, ..Found::default() };
        assert_eq!(holder(&w, other), Holder::PassOtherDropped);
        assert_eq!(holder(&w, Found { pass_other: 1, ..other }), Holder::PassOtherKept, "one slot shows nothing yet, or through an unordered view");
        assert_eq!(holder(&Window { plain_sized: false, ..w }, other), Holder::PassOtherKept, "a tail, in place or with a card side");
    }

    #[test]
    fn without_the_pass_the_copy_is_asked_before_the_buffer() {
        let none = Found::default();
        let slot = Found { slots: 2, slot: 40, ..Found::default() };
        assert_eq!(holder(&window(1, MIB, Place::Sized, Some(90), (1, 1)), slot), Holder::CopyElse);
        // Lists' root views, when they are all that holds the copy: by the
        // list furthest from its reset.
        let roots = |holders: u32, root_holds: [u32; 3]| Window { root_holds, ..window(1, MIB, Place::Tail, Some(90), (holders, 0)) };
        assert_eq!(holder(&roots(3, [0, 0, 3]), none), Holder::RootSent);
        assert_eq!(holder(&roots(3, [0, 1, 2]), none), Holder::RootClosed);
        assert_eq!(holder(&roots(3, [1, 1, 1]), slot), Holder::RootOpen);
        assert_eq!(holder(&roots(3, [0, 0, 2]), none), Holder::CopyElse, "one more holds it that is not a root view");
        assert_eq!(holder(&roots(1, [0, 0, 1]), Found { pass: 1, pass_shown: 1, pass_passed: 1, ..Found::default() }), Holder::PassShownPassed, "the pass first");
        assert_eq!(holder(&window(1, MIB, Place::Sized, Some(90), (0, 2)), slot), Holder::Slot);
        assert_eq!(holder(&window(1, MIB, Place::Sized, Some(90), (0, 1)), none), Holder::BufferElse);
        assert_eq!(holder(&window(1, MIB, Place::Sized, Some(90), (0, 0)), none), Holder::Nothing);
    }

    #[test]
    fn only_what_nothing_asked_for_is_counted_and_only_the_long_ones_by_holder_and_memory() {
        let windows = [
            // Asked for this frame, or within the short time: not counted.
            window(1, 4 * MIB, Place::Tail, None, (5, 5)),
            window(2, 4 * MIB, Place::Tail, Some(9), (5, 5)),
            // The short time: counted, not looked at closer.
            window(3, MIB, Place::Sized, Some(10), (1, 0)),
            window(4, MIB, Place::Mapped, Some(59), (0, 0)),
            // The long time.
            window(5, MIB, Place::Sized, Some(60), (1, 1)),
            window(6, 2 * MIB, Place::Tail, Some(300), (1, 1)),
            window(7, 3 * MIB, Place::Mapped, Some(61), (0, 0)),
            window(8, 5 * MIB, Place::Mapped, Some(61), (1, 1)),
        ];
        let walked = std::cell::Cell::new(0);
        let c = count(&windows, |w| {
            walked.set(walked.get() + 1);
            if w.copy == 7 { Found::default() } else { Found { pass: 1, pass_slot: 100 + w.copy as u32, ..Found::default() } }
        });
        assert_eq!(c.short, Sum { windows: 6, bytes: 13 * MIB });
        assert_eq!(c.long, Sum { windows: 4, bytes: 11 * MIB });
        assert_eq!(c.oldest_s, 300);
        assert_eq!(c.places[Place::Sized as usize], Sum { windows: 1, bytes: MIB });
        assert_eq!(c.places[Place::Tail as usize], Sum { windows: 1, bytes: 2 * MIB });
        assert_eq!(c.places[Place::Mapped as usize], Sum { windows: 2, bytes: 8 * MIB });
        // A holder's windows by the memory they are in: RAM apart from the card's.
        // (No slot shows them and none shows another buffer: kept.)
        let alone = c.holders[Holder::PassOtherKept as usize];
        assert_eq!(alone, [Sum { windows: 2, bytes: 3 * MIB }, Sum { windows: 1, bytes: 5 * MIB }, Sum::default()]);
        assert_eq!(c.holders[Holder::Nothing as usize][1], Sum { windows: 1, bytes: 3 * MIB });
        // (Window 7 is stamped: odd copies are, in these tests.)
        assert_eq!(c.stamped_unheld, Sum { windows: 1, bytes: 3 * MIB });
        // The heaps are asked about the long ones alone, and those are the wanted.
        assert_eq!(walked.get(), 4);
        assert_eq!(wanted(&windows).map(|w| w.copy).collect::<Vec<_>>(), [5, 6, 7, 8]);
        // The largest of a holder is its example.
        let (example, found) = c.examples[Holder::PassOtherKept as usize].expect("an example");
        assert_eq!((example.copy, found.pass_slot), (8, 108));
        // The holders' sums are the long ones', each once.
        assert_eq!(c.holders.iter().flatten().map(|s| s.windows).sum::<u64>(), c.long.windows);
        assert_eq!(c.holders.iter().flatten().map(|s| s.bytes).sum::<u64>(), c.long.bytes);
    }

    /// A heap of `slots` buffer slots for the walk: the pass's table (slot
    /// `i` keeps copy `copy(i)`), and what each slot shows.
    fn heap(slots: u32, copy: impl Fn(u32) -> Option<usize>, shows: impl Fn(u32) -> Option<usize>) -> (Vec<u32>, std::sync::Mutex<Vec<Option<usize>>>, Vec<std::sync::Mutex<Option<usize>>>) {
        ((0..slots).collect(), std::sync::Mutex::new((0..slots).map(&copy).collect()), (0..slots).map(|i| std::sync::Mutex::new(shows(i))).collect())
    }

    fn walk(heap: &(Vec<u32>, std::sync::Mutex<Vec<Option<usize>>>, Vec<std::sync::Mutex<Option<usize>>>), known: Heap, windows: &[Window], out: &mut Walked) {
        let copies: std::collections::HashMap<usize, usize> = wanted(windows).map(|w| (w.copy, w.buffer)).collect();
        let buffers: std::collections::HashSet<usize> = wanted(windows).map(|w| w.buffer).collect();
        // (Odd slots' views are unordered ones, in these tests.)
        walk_heap(&heap.0, known, &copies, &buffers, &heap.1, |table, slot| table[slot as usize], |slot| *heap.2[slot as usize].lock().unwrap(), |slot| slot % 2 == 1, out);
    }

    #[test]
    fn the_walk_finds_the_pass_s_slots_and_the_slots_that_show_across_pieces_and_heaps() {
        // Copies 10 and 20 (buffers 11 and 21) are walked for; 30 is not.
        let windows = [
            window(10, MIB, Place::Sized, Some(90), (2, 1)),
            window(20, MIB, Place::Sized, Some(90), (1, 2)),
            window(30, MIB, Place::Sized, Some(5), (1, 1)),
        ];
        let far = PIECE as u32 + 6;
        // The pass keeps 10 for slot 3 (which shows it) and for a slot in the
        // next piece (which shows another buffer); 20 for no slot, shown by
        // two; 30 kept and shown, and not looked for.
        let first = heap(
            far + 10,
            |i| if i == 3 || i == far { Some(10) } else if i == 4 { Some(30) } else { None },
            |i| if i == 3 { Some(11) } else if i == far { Some(999) } else if i == 4 { Some(31) } else if i == 9 || i == far + 1 { Some(21) } else { None },
        );
        // Another heap, not passed over lately but bound, keeps 10 for a slot
        // that shows it and for one that shows another buffer through an
        // unordered view (an odd slot).
        let second = heap(8, |i| (i == 6 || i == 7).then_some(10), |i| if i == 6 { Some(11) } else if i == 7 { Some(998) } else { None });
        let mut out = Walked::default();
        walk(&first, Heap { passed: true, bound: true }, &windows, &mut out);
        walk(&second, Heap { passed: false, bound: true }, &windows, &mut out);
        assert_eq!(out.slots, u64::from(far) + 10 + 8);
        assert_eq!(out.by_copy.len(), 1);
        // (Slot `far` is even: its other buffer is shown through a view that
        // is not unordered; slot 7's is not counted.)
        assert_eq!(out.by_copy[&10], Found { pass: 4, pass_slot: 3, pass_shown: 2, pass_passed: 2, pass_bound: 4, pass_other: 1, slots: 0, slot: 0 });
        assert_eq!(out.by_buffer[&21], Found { slots: 2, slot: 9, ..Found::default() });
        // (Shown by the slots the pass keeps it for: counted as shown too.)
        assert_eq!(out.by_buffer[&11].slots, 2);
        assert!(!out.by_buffer.contains_key(&31));
    }

    #[test]
    fn a_heap_was_passed_over_if_its_count_of_passes_moved() {
        let heap = 0x7e57_0000_1000usize;
        assert!(passed_since(heap, 40), "first seen: not known to be quiet");
        assert!(!passed_since(heap, 40));
        assert!(passed_since(heap, 41));
        assert!(!passed_since(heap, 41));
    }

    #[test]
    fn the_pass_part_says_totals_and_what_the_last_line_added() {
        let all = [40, 12, 30 * MIB, 900, 3, 10, 25 * MIB, 1, 2 * MIB];
        let added = [4, 2, 5 * MIB, 90, 1, 2, 6 * MIB, 0, 0];
        let line = pass_text((all, added));
        assert!(line.contains("VICTORY_PASS_SHOWN_ONLY=1"), "{line}");
        assert!(line.contains("slots no copy was kept for 40 (4), windows first not kept so 12 30 MB (2 5 MB), lookups not done 900 (90)"), "{line}");
        assert!(line.contains("the sweep let go 10 25 MB (2 6 MB), made again within 10 s 1 2 MB (0 0 MB)"), "{line}");
        assert!(!line.contains('\n'), "one line");
    }

    #[test]
    fn the_sweep_part_says_the_idle_time_and_what_went_since_the_line_before() {
        let line = sweep_text(5_000, [120, 300 * MIB], [100, 250 * MIB]);
        assert_eq!(line, "THE SWEEP OF WINDOWS: idle time in force 5000 ms; let go since the start 120 300 MB, since the line before 20 50 MB");
    }

    #[test]
    fn the_line_says_it_is_off_or_the_holders_by_memory_a_slot_and_what_it_took() {
        let off = text(None);
        assert!(off.contains("not counted (VICTORY_WINDOW_HOLDS=1 counts them"), "{off}");
        let windows = [window(6, 2 * MIB, Place::Sized, Some(300), (1, 1)), window(8, 3 * MIB, Place::Mapped, Some(70), (1, 1))];
        let c = count(&windows, |_| Found { pass: 3, pass_slot: 4242, pass_shown: 1, pass_passed: 1, ..Found::default() });
        let took = Took { all: std::time::Duration::from_micros(250), pass_lock: std::time::Duration::from_micros(12), windows_lock: std::time::Duration::from_micros(7), slots: 83_000 };
        let line = text(Some((&c, took)));
        assert!(line.contains("not asked for is not unused, and no holder here says a window is not read"), "{line}");
        assert!(line.contains("bound by no list since the line before (proven for that time only"), "{line}");
        assert!(line.contains("what VICTORY_PASS_SHOWN_ONLY=1 keeps no copy of"), "{line}");
        assert!(line.contains("for 10 s 2 5 MB, for 60 s 2 5 MB, the longest 300 s"), "{line}");
        assert!(line.contains("NOT IDLE BY THIS"), "{line}");
        assert!(line.contains("every frame): 2 5 MB (in the PC's memory 1 2 MB, in card memory the CPU maps 1 3 MB, in place or with a side on the card 0 0 MB; the largest 0x800000+0x300000, 70 s, slot 4242 of 3 the pass keeps it for"), "{line}");
        assert!(line.contains("nothing (the sweep's): 0 0 MB (in the PC's memory 0 0 MB"), "{line}");
        assert!(line.contains("counted in 0.25 ms, 83000 slots walked, a pass's table locked for 12 us at most, the table of windows read-locked for 7 us at most"), "{line}");
        assert!(!line.contains('\n'), "one line");
    }

    /// Cost: a counting of a gameplay's windows (3,700, a fifth of them not
    /// asked for a minute) over a heap of 83,000 buffer slots, each with a
    /// lock of its own as a title slot has, the pass's table a mutex taken a
    /// piece at a time. By hand:
    /// `<test exe> window_holds::tests::cost_of_counting --exact --ignored --nocapture`.
    #[test]
    #[ignore = "cost test: prints the time of a counting; run alone with --nocapture"]
    fn cost_of_counting() {
        const SLOTS: u32 = 83_000;
        let windows: Vec<Window> = (0..3700usize)
            .map(|i| {
                let place = [Place::Sized, Place::Tail, Place::Mapped][i % 3];
                window(0x1000 + i * 64, MIB, place, (i % 5 == 0).then_some(60 + i as u64 % 240), ((i % 2) as u32, (i % 3) as u32))
            })
            .collect();
        // Every slot keeps a copy and shows its buffer, the windows' in turn.
        let copy_of = |i: u32| windows[i as usize % windows.len()].copy;
        let heap = heap(SLOTS, |i| Some(copy_of(i)), |i| Some(copy_of(i) + 1));
        let rounds = 50;
        let began = std::time::Instant::now();
        let (mut long, mut longest, mut walked_slots) = (0, std::time::Duration::ZERO, 0);
        for _ in 0..rounds {
            let mut out = Walked::default();
            walk(&heap, Heap { passed: true, bound: true }, std::hint::black_box(&windows), &mut out);
            let c = count(&windows, |w| {
                let pass = out.by_copy.get(&w.copy).copied().unwrap_or_default();
                let slots = out.by_buffer.get(&w.buffer).copied().unwrap_or_default();
                Found { slots: slots.slots, slot: slots.slot, ..pass }
            });
            long += c.long.windows;
            longest = longest.max(out.longest_lock);
            walked_slots = out.slots;
            assert_eq!(c.holders[Holder::PassShownPassed as usize].iter().map(|s| s.windows).sum::<u64>(), 740);
        }
        let ms = began.elapsed().as_secs_f64() * 1e3 / f64::from(rounds);
        println!(
            "COST window_holds: {ms:.2} ms a counting of {} windows ({} of them walked for) over {walked_slots} slots, one thread, no contention; the pass's table locked for {} us at most ({} slots a piece)",
            windows.len(),
            long / u64::from(rounds as u32),
            longest.as_micros(),
            PIECE,
        );
        assert_eq!(long / u64::from(rounds as u32), 740);
        // The same beside a pass: a thread that holds the table for half a
        // millisecond of every millisecond, as a pass over a heap does for
        // longer. What the counting takes then, and the longest that thread
        // waited for its table.
        let stop = std::sync::atomic::AtomicBool::new(false);
        let waited = std::sync::atomic::AtomicU64::new(0);
        let spin = |us: u64| {
            let began = std::time::Instant::now();
            while began.elapsed().as_micros() < u128::from(us) {
                std::hint::spin_loop();
            }
        };
        let (mut beside_ms, mut beside_lock) = (0.0, std::time::Duration::ZERO);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let asked = std::time::Instant::now();
                    let table = heap.1.lock().unwrap();
                    waited.fetch_max(asked.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
                    spin(500);
                    drop(table);
                    spin(500);
                }
            });
            let began = std::time::Instant::now();
            let rounds = 20;
            for _ in 0..rounds {
                let mut out = Walked::default();
                walk(&heap, Heap { passed: true, bound: true }, std::hint::black_box(&windows), &mut out);
                beside_lock = beside_lock.max(out.longest_lock);
            }
            beside_ms = began.elapsed().as_secs_f64() * 1e3 / f64::from(rounds);
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        println!(
            "COST window_holds beside a pass that holds its table 0.5 ms of every 1 ms: {beside_ms:.2} ms a walk, the table locked for {} us at most by the walk; the pass waited {} us at most for its table",
            beside_lock.as_micros(),
            waited.load(std::sync::atomic::Ordering::Relaxed),
        );
        println!("COST window_holds: not in these numbers: the table of windows read in pieces of 512 with a pair of COM calls for each window not asked for 10 s (`shadow::windows_asked`: real copies, on a card), and the slots' own locks under threads that record");
    }

    /// The line's part for `VICTORY_WINDOW_WITHIN`: one line, the counts in
    /// their places, and off said as off.
    #[test]
    fn the_windows_served_from_a_longer_one_are_said() {
        let on = within_text(true, [3, 5 * MIB, 700, 2, 1], 2);
        assert!(on.contains("(VICTORY_WINDOW_WITHIN=1; on), since the start: windows not made because a live window holds all of them 3 5 MB, standing now 2, lookups answered from a standing choice 700, choices ended because their window went 2, windows made and given up for a choice that came meanwhile 1"), "{on}");
        let off = within_text(false, [0; 5], 0);
        assert!(off.contains("off, and nothing here moves") && !off.contains('\n') && !on.contains('\n'), "{off}");
    }

    /// What sent lists keep is said as a count, on one line.
    #[test]
    fn what_sent_lists_keep_is_a_count() {
        let on = sent_text(true, 2, [40, 300, 700 * MIB, 1]);
        assert!(on.contains("since the start: 2 (such a list") && on.contains("(a count, nothing is let go; VICTORY_WINDOW_HOLDS=1), since the start: recordings whose every submission landed before their list's reset 40, the windows their root views held then 300 700 MB") && on.ends_with("sent again later 1"), "{on}");
        let off = sent_text(false, 0, [0; 4]);
        assert!(off.contains("not counted without VICTORY_WINDOW_HOLDS=1") && !off.contains(char::from(10)) && !on.contains(char::from(10)), "{off}");
    }
}
